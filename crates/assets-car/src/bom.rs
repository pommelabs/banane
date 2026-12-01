//! BOM ("bill of materials") files: the container format that `Assets.car`
//! uses. A BOM file is a set of numbered blocks, an index of where each block
//! lives, and a table of named variables that point at blocks. Some variables
//! are B+trees of key/value pairs. Every BOM structure is big-endian.
//!
//! The layout follows public reverse-engineering work (osxbom's `bom.h`) and
//! observation of files produced from our own inputs; see
//! `docs/formats/assets-car.md`.

use anyhow::{bail, Context, Result};

/// A key in a BOM tree: either the number of a block holding the key bytes, or
/// a 32-bit value stored inline in the tree (used by `BITMAPKEYS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeKey {
    Bytes(Vec<u8>),
    Inline(u32),
}

/// Builds a BOM file.
#[derive(Debug, Default)]
pub struct BomWriter {
    /// Block 0 is the null block.
    blocks: Vec<Vec<u8>>,
    vars: Vec<(String, u32)>,
}

const HEADER_SIZE: usize = 512;

fn align16(n: usize) -> usize {
    (n + 15) & !15
}

impl BomWriter {
    pub fn new() -> BomWriter {
        BomWriter {
            blocks: vec![Vec::new()],
            vars: Vec::new(),
        }
    }

    /// Adds a block and returns its number.
    pub fn add_block(&mut self, data: Vec<u8>) -> u32 {
        self.blocks.push(data);
        (self.blocks.len() - 1) as u32
    }

    /// Adds a block and names it.
    pub fn add_named_block(&mut self, name: &str, data: Vec<u8>) -> u32 {
        let id = self.add_block(data);
        self.vars.push((name.to_string(), id));
        id
    }

    /// Adds a named B+tree. `entries` must already be in the order readers
    /// search them in. All entries go into a single leaf; the node size grows
    /// to fit them.
    pub fn add_tree(&mut self, name: &str, entries: Vec<(TreeKey, Vec<u8>)>, node_size: u32) {
        let inline = entries.iter().any(|(k, _)| matches!(k, TreeKey::Inline(_)));
        // The tree header comes first so its number is lower than its nodes'.
        let tree = self.add_block(Vec::new());
        let needed = 12 + 8 * entries.len();
        let mut size = node_size as usize;
        while size < needed {
            size *= 2;
        }
        let leaf = self.add_block(Vec::new());
        let mut paths = Vec::with_capacity(size);
        paths.extend_from_slice(&1u16.to_be_bytes()); // isLeaf
        paths.extend_from_slice(&(entries.len() as u16).to_be_bytes());
        paths.extend_from_slice(&0u32.to_be_bytes()); // forward
        paths.extend_from_slice(&0u32.to_be_bytes()); // backward
        let count = entries.len() as u32;
        for (key, value) in entries {
            let key = match key {
                TreeKey::Bytes(b) => self.add_block(b),
                TreeKey::Inline(v) => v,
            };
            let value = self.add_block(value);
            paths.extend_from_slice(&value.to_be_bytes());
            paths.extend_from_slice(&key.to_be_bytes());
        }
        paths.resize(size, 0);
        self.blocks[leaf as usize] = paths;

        let mut t = Vec::with_capacity(21);
        t.extend_from_slice(b"tree");
        t.extend_from_slice(&1u32.to_be_bytes()); // version
        t.extend_from_slice(&leaf.to_be_bytes()); // child
        t.extend_from_slice(&(size as u32).to_be_bytes()); // node size
        t.extend_from_slice(&count.to_be_bytes()); // entry count
        t.push(inline as u8);
        self.blocks[tree as usize] = t;
        self.vars.push((name.to_string(), tree));
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE];
        let mut addrs = vec![(0u32, 0u32)];
        for b in &self.blocks[1..] {
            let at = out.len();
            out.extend_from_slice(b);
            addrs.push((at as u32, b.len() as u32));
            out.resize(align16(out.len()), 0);
        }
        let vars_at = out.len();
        out.extend_from_slice(&(self.vars.len() as u32).to_be_bytes());
        for (name, id) in &self.vars {
            out.extend_from_slice(&id.to_be_bytes());
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
        }
        let vars_len = out.len() - vars_at;
        out.resize(align16(out.len()), 0);
        let index_at = out.len();
        let capacity = self.blocks.len().div_ceil(256) * 256;
        out.extend_from_slice(&(capacity as u32).to_be_bytes());
        for i in 0..capacity {
            let (a, l) = addrs.get(i).copied().unwrap_or((0, 0));
            out.extend_from_slice(&a.to_be_bytes());
            out.extend_from_slice(&l.to_be_bytes());
        }
        // Free list: empty.
        out.extend_from_slice(&[0u8; 20]);
        let index_len = out.len() - index_at;

        out[..8].copy_from_slice(b"BOMStore");
        let fields = [
            1u32,
            (self.blocks.len() - 1) as u32,
            index_at as u32,
            index_len as u32,
            vars_at as u32,
            vars_len as u32,
        ];
        for (i, f) in fields.iter().enumerate() {
            out[8 + 4 * i..12 + 4 * i].copy_from_slice(&f.to_be_bytes());
        }
        out
    }
}

/// Reads a BOM file.
pub struct Bom<'a> {
    data: &'a [u8],
    index_at: usize,
    index_count: usize,
    vars: Vec<(String, u32)>,
}

fn be32(d: &[u8], at: usize) -> Result<u32> {
    let b = d.get(at..at + 4).context("BOM truncated")?;
    Ok(u32::from_be_bytes(b.try_into().unwrap()))
}

impl<'a> Bom<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Bom<'a>> {
        if data.get(..8) != Some(b"BOMStore".as_slice()) {
            bail!("not a BOM file");
        }
        let index_at = be32(data, 16)? as usize;
        let vars_at = be32(data, 24)? as usize;
        let index_count = be32(data, index_at)? as usize;
        let mut vars = Vec::new();
        let n = be32(data, vars_at)?;
        let mut at = vars_at + 4;
        for _ in 0..n {
            let id = be32(data, at)?;
            let len = *data.get(at + 4).context("BOM truncated")? as usize;
            let name = data.get(at + 5..at + 5 + len).context("BOM truncated")?;
            vars.push((String::from_utf8_lossy(name).into_owned(), id));
            at += 5 + len;
        }
        Ok(Bom {
            data,
            index_at,
            index_count,
            vars,
        })
    }

    pub fn var_names(&self) -> Vec<&str> {
        self.vars.iter().map(|(n, _)| n.as_str()).collect()
    }

    pub fn block(&self, id: u32) -> Result<&'a [u8]> {
        if id as usize >= self.index_count {
            bail!("BOM block {id} out of range");
        }
        let at = self.index_at + 4 + 8 * id as usize;
        let addr = be32(self.data, at)? as usize;
        let len = be32(self.data, at + 4)? as usize;
        self.data
            .get(addr..addr + len)
            .context("BOM block out of bounds")
    }

    pub fn named_block(&self, name: &str) -> Result<Option<&'a [u8]>> {
        match self.vars.iter().find(|(n, _)| n == name) {
            Some((_, id)) => Ok(Some(self.block(*id)?)),
            None => Ok(None),
        }
    }

    /// The entries of a named tree, in stored order.
    pub fn tree(&self, name: &str) -> Result<Vec<(TreeKey, &'a [u8])>> {
        let Some(t) = self.named_block(name)? else {
            return Ok(Vec::new());
        };
        if t.get(..4) != Some(b"tree".as_slice()) {
            bail!("{name} is not a BOM tree");
        }
        let inline = t.get(20).copied().unwrap_or(0) != 0;
        let mut node = self.block(be32(t, 8)?)?;
        // Descend to the leftmost leaf.
        while u16::from_be_bytes([node[0], node[1]]) == 0 {
            node = self.block(be32(node, 12)?)?;
        }
        let mut out = Vec::new();
        loop {
            let count = u16::from_be_bytes([node[2], node[3]]) as usize;
            for i in 0..count {
                let value = be32(node, 12 + 8 * i)?;
                let key = be32(node, 16 + 8 * i)?;
                let key = if inline {
                    TreeKey::Inline(key)
                } else {
                    TreeKey::Bytes(self.block(key)?.to_vec())
                };
                out.push((key, self.block(value)?));
            }
            let fwd = be32(node, 4)?;
            if fwd == 0 {
                break;
            }
            node = self.block(fwd)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut w = BomWriter::new();
        w.add_named_block("HEADER", b"hello".to_vec());
        w.add_tree(
            "TREE",
            vec![
                (TreeKey::Bytes(b"a".to_vec()), b"1".to_vec()),
                (TreeKey::Bytes(b"b".to_vec()), b"22".to_vec()),
            ],
            4096,
        );
        w.add_tree("INLINE", vec![(TreeKey::Inline(7), b"x".to_vec())], 1024);
        let bytes = w.to_bytes();
        let r = Bom::parse(&bytes).unwrap();
        assert_eq!(r.var_names(), vec!["HEADER", "TREE", "INLINE"]);
        assert_eq!(r.named_block("HEADER").unwrap().unwrap(), b"hello");
        let t = r.tree("TREE").unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[1], (TreeKey::Bytes(b"b".to_vec()), b"22".as_slice()));
        assert_eq!(r.tree("INLINE").unwrap()[0].0, TreeKey::Inline(7));
    }
}
