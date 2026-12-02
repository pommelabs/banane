//! Reader for OpenStep-style ("old-style ASCII") property lists.
//!
//! This is the format of `project.pbxproj`: dictionaries in `{ key = value; }`,
//! arrays in `( a, b, )`, quoted or bare strings, `<hex>` data, and C-style
//! comments.

use indexmap::IndexMap;
use std::fmt;

/// A parsed value. Every scalar is a string, as in the format itself.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(String),
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(IndexMap<String, Value>),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_dict(&self) -> Option<&IndexMap<String, Value>> {
        match self {
            Value::Dict(d) => Some(d),
            _ => None,
        }
    }
    /// Looks up `key` when this is a dictionary.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_dict()?.get(key)
    }
    /// Looks up `key` and returns it as a string.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }
}

/// A parse failure with its byte offset and line number.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub message: String,
    pub offset: usize,
    pub line: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for Error {}

/// Parses a complete document. A leading `// !$*UTF8*$!` marker is allowed.
pub fn parse(input: &str) -> Result<Value, Error> {
    let mut p = Parser {
        s: input.as_bytes(),
        i: 0,
    };
    p.skip_ws()?;
    let v = p.value()?;
    p.skip_ws()?;
    if p.i != p.s.len() {
        return Err(p.err("unexpected text after the top-level value"));
    }
    Ok(v)
}

/// Parses a `.strings` file: the entries of a dictionary without the
/// surrounding braces (`"key" = "value";`). A key on its own (`"key";`) maps
/// to itself, as Foundation reads it.
pub fn parse_strings(input: &str) -> Result<IndexMap<String, String>, Error> {
    let mut p = Parser {
        s: input.as_bytes(),
        i: 0,
    };
    let mut map = IndexMap::new();
    loop {
        p.skip_ws()?;
        if p.peek().is_none() {
            return Ok(map);
        }
        let key = p.string()?;
        p.skip_ws()?;
        let value = if p.peek() == Some(b'=') {
            p.i += 1;
            p.string()?
        } else {
            key.clone()
        };
        p.expect(b';')?;
        map.insert(key, value);
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

fn is_bare(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'+' | b'/' | b':' | b'.' | b'-')
}

impl<'a> Parser<'a> {
    fn err(&self, msg: &str) -> Error {
        let line = 1 + self.s[..self.i.min(self.s.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count();
        Error {
            message: msg.to_string(),
            offset: self.i,
            line,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) -> Result<(), Error> {
        loop {
            match self.peek() {
                Some(c) if c.is_ascii_whitespace() => self.i += 1,
                Some(b'/') if self.s.get(self.i + 1) == Some(&b'/') => {
                    while let Some(c) = self.peek() {
                        self.i += 1;
                        if c == b'\n' {
                            break;
                        }
                    }
                }
                Some(b'/') if self.s.get(self.i + 1) == Some(&b'*') => {
                    self.i += 2;
                    loop {
                        match self.peek() {
                            None => return Err(self.err("unterminated comment")),
                            Some(b'*') if self.s.get(self.i + 1) == Some(&b'/') => {
                                self.i += 2;
                                break;
                            }
                            _ => self.i += 1,
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), Error> {
        self.skip_ws()?;
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.err(&format!("expected '{}'", c as char)))
        }
    }

    fn value(&mut self) -> Result<Value, Error> {
        self.skip_ws()?;
        match self.peek() {
            Some(b'{') => self.dict(),
            Some(b'(') => self.array(),
            Some(b'<') => self.data(),
            Some(b'"') | Some(b'\'') => Ok(Value::String(self.quoted()?)),
            Some(c) if is_bare(c) => Ok(Value::String(self.bare())),
            Some(_) => Err(self.err("unexpected character")),
            None => Err(self.err("unexpected end of input")),
        }
    }

    fn string(&mut self) -> Result<String, Error> {
        self.skip_ws()?;
        match self.peek() {
            Some(b'"') | Some(b'\'') => self.quoted(),
            Some(c) if is_bare(c) => Ok(self.bare()),
            _ => Err(self.err("expected a string")),
        }
    }

    fn bare(&mut self) -> String {
        let start = self.i;
        while matches!(self.peek(), Some(c) if is_bare(c)) {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.i]).into_owned()
    }

    fn quoted(&mut self) -> Result<String, Error> {
        let q = self.s[self.i];
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            match self.peek() {
                None => return Err(self.err("unterminated string")),
                Some(c) if c == q => {
                    self.i += 1;
                    break;
                }
                Some(b'\\') => {
                    self.i += 1;
                    let c = self.peek().ok_or_else(|| self.err("unterminated escape"))?;
                    self.i += 1;
                    match c {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'a' => out.push(7),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'v' => out.push(11),
                        b'U' => {
                            let hex = self
                                .s
                                .get(self.i..self.i + 4)
                                .ok_or_else(|| self.err("short \\U escape"))?;
                            let n = u32::from_str_radix(std::str::from_utf8(hex).unwrap_or(""), 16)
                                .map_err(|_| self.err("bad \\U escape"))?;
                            self.i += 4;
                            let ch = char::from_u32(n).unwrap_or('\u{FFFD}');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        b'0'..=b'7' => {
                            let mut n = (c - b'0') as u32;
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        n = n * 8 + (d - b'0') as u32;
                                        self.i += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(n as u8);
                        }
                        other => out.push(other),
                    }
                }
                Some(c) => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn data(&mut self) -> Result<Value, Error> {
        self.i += 1;
        let mut hex = Vec::new();
        loop {
            match self.peek() {
                None => return Err(self.err("unterminated data")),
                Some(b'>') => {
                    self.i += 1;
                    break;
                }
                Some(c) if c.is_ascii_hexdigit() => {
                    hex.push(c);
                    self.i += 1;
                }
                Some(c) if c.is_ascii_whitespace() => self.i += 1,
                Some(_) => return Err(self.err("bad character in data")),
            }
        }
        if hex.len() % 2 != 0 {
            return Err(self.err("odd number of hex digits in data"));
        }
        let bytes = hex
            .chunks(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect();
        Ok(Value::Data(bytes))
    }

    fn array(&mut self) -> Result<Value, Error> {
        self.i += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws()?;
            if self.peek() == Some(b')') {
                self.i += 1;
                return Ok(Value::Array(items));
            }
            items.push(self.value()?);
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b')') => {}
                _ => return Err(self.err("expected ',' or ')' in array")),
            }
        }
    }

    fn dict(&mut self) -> Result<Value, Error> {
        self.i += 1;
        let mut map = IndexMap::new();
        loop {
            self.skip_ws()?;
            if self.peek() == Some(b'}') {
                self.i += 1;
                return Ok(Value::Dict(map));
            }
            let key = self.string()?;
            self.expect(b'=')?;
            let v = self.value()?;
            self.expect(b';')?;
            map.insert(key, v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pbxproj_shapes() {
        let src = r#"// !$*UTF8*$!
{
    archiveVersion = 1;
    objects = {
        /* Begin PBXBuildFile section */
        13B07F961A680F5B00A75B9A /* main.m in Sources */ = {isa = PBXBuildFile; fileRef = 13B07FB71A68108700A75B9A /* main.m */; };
        A1 = {isa = XCBuildConfiguration; buildSettings = { OTHER_LDFLAGS = ("-ObjC", "$(inherited)", ); PRODUCT_NAME = "$(TARGET_NAME)"; }; name = Debug; };
    };
    rootObject = 83CBB9F71A601CBA00E9B192 /* Project object */;
    data = <0fA1>;
    quoted = "a \"b\" \n\U00e9";
}"#;
        let v = parse(src).unwrap();
        assert_eq!(v.get_str("archiveVersion"), Some("1"));
        let objs = v.get("objects").unwrap();
        let bf = objs.get("13B07F961A680F5B00A75B9A").unwrap();
        assert_eq!(bf.get_str("isa"), Some("PBXBuildFile"));
        let flags = objs
            .get("A1")
            .unwrap()
            .get("buildSettings")
            .unwrap()
            .get("OTHER_LDFLAGS")
            .unwrap();
        assert_eq!(flags.as_array().unwrap().len(), 2);
        assert_eq!(v.get("data"), Some(&Value::Data(vec![0x0f, 0xa1])));
        assert_eq!(v.get_str("quoted"), Some("a \"b\" \n\u{e9}"));
    }

    #[test]
    fn parses_strings_files() {
        let src = "/* Localized versions of Info.plist keys */\n\n\
            \"CFBundleDisplayName\" = \"Hello \\\"Godot\\\"\";\n\
            // a comment\n\
            NSCameraUsageDescription = \"Camera\\nplease\";\n\
            \"Alone\";\n";
        let m = parse_strings(src).unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m["CFBundleDisplayName"], "Hello \"Godot\"");
        assert_eq!(m["NSCameraUsageDescription"], "Camera\nplease");
        assert_eq!(m["Alone"], "Alone");
        assert!(parse_strings("/* only a comment */\n").unwrap().is_empty());
        assert!(parse_strings("\"a\" = \"b\"").is_err());
    }

    #[test]
    fn reports_line_of_error() {
        let e = parse("{\n a = b\n}").unwrap_err();
        assert_eq!(e.line, 3);
    }
}
