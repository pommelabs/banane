//! `momc`: compiles Xcode 3 Core Data models (`<Name>.xcdatamodel`
//! bundles) to the `.mom` files apps load with NSManagedObjectModel.
//!
//! An Xcode 3 model keeps its entities in `elements`, an NSKeyedArchiver
//! archive of Xcode's own model classes (XDPMModel, XDPMEntity,
//! XDPMAttribute, XDPMRelationship), whose Core Data settings live in
//! "stereotype" property buckets (`XD_PSK_*`, `XD_PPSK_*`, `XD_PAttK_*`,
//! `XD_PRK_*`). The `.mom` is an NSKeyedArchiver archive of
//! NSManagedObjectModel. What's written here follows Xcode 27.2's output
//! for the models in pommelabs/conformance corpus/momc; settings not seen
//! there yet are rejected rather than guessed.

use anyhow::{anyhow, bail, Context, Result};
use plist::{Dictionary, Uid, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// The momc build Xcode 27.2 records in each model.
const COMPILER_TOOL_VERSION: f64 = 25436.0;
const COMPILER_XCODE_VERSION: u64 = 270200;

#[derive(Debug)]
struct Entity {
    name: String,
    class_name: String,
    attributes: Vec<Attribute>,
    relationships: Vec<Relationship>,
}

#[derive(Debug)]
struct Attribute {
    name: String,
    kind: u64,
}

#[derive(Debug)]
struct Relationship {
    name: String,
    destination: String,
    inverse: Option<String>,
    min: i64,
    max: i64,
    delete_rule: i64,
}

/// Compiles `<dir>/elements` to the bytes of a `.mom`.
pub fn compile_xcdatamodel(dir: &Path) -> Result<Vec<u8>> {
    let path = dir.join("elements");
    if !path.exists() {
        bail!(
            "{}: only Xcode 3 models (with an elements file) are supported by banane yet",
            dir.display()
        );
    }
    let v = Value::from_file(&path).with_context(|| format!("reading {}", path.display()))?;
    let entities = read_elements(&v).with_context(|| format!("reading {}", path.display()))?;
    write_mom(&entities)
}

/// Reads an Xcode 3 `elements` archive.
struct Elements<'a> {
    objects: &'a [Value],
}

impl<'a> Elements<'a> {
    /// The object a value stands for: a UID's object, or the value itself.
    /// `$null` becomes None.
    fn deref(&self, v: &'a Value) -> Option<&'a Value> {
        let v = match v {
            Value::Uid(u) => self.objects.get(u.get() as usize)?,
            v => v,
        };
        match v {
            Value::String(s) if s == "$null" => None,
            v => Some(v),
        }
    }

    fn get(&self, d: &'a Dictionary, key: &str) -> Option<&'a Value> {
        self.deref(d.get(key)?)
    }

    fn dict(&self, d: &'a Dictionary, key: &str) -> Result<&'a Dictionary> {
        self.get(d, key)
            .and_then(Value::as_dictionary)
            .ok_or_else(|| anyhow!("{key} missing"))
    }

    fn class(&self, d: &'a Dictionary) -> Option<&'a str> {
        self.get_class(d.get("$class")?)
    }

    fn get_class(&self, v: &'a Value) -> Option<&'a str> {
        self.deref(v)?
            .as_dictionary()?
            .get("$classname")?
            .as_string()
    }

    fn name(&self, d: &'a Dictionary) -> Result<&'a str> {
        self.get(d, "_name")
            .and_then(Value::as_string)
            .ok_or_else(|| anyhow!("element without a name"))
    }

    /// An NSDictionary's or NSArray's entries; for a dictionary, by key.
    fn entries(&self, d: &'a Dictionary) -> Result<Vec<(Option<&'a str>, &'a Dictionary)>> {
        let objects = d
            .get("NS.objects")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("collection without objects"))?;
        let keys = d.get("NS.keys").and_then(Value::as_array);
        let mut out = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            let key = match keys {
                Some(k) => Some(
                    k.get(i)
                        .and_then(|k| self.deref(k))
                        .and_then(Value::as_string)
                        .ok_or_else(|| anyhow!("dictionary key is not a string"))?,
                ),
                None => None,
            };
            let o = self
                .deref(o)
                .and_then(Value::as_dictionary)
                .ok_or_else(|| anyhow!("unexpected collection member"))?;
            out.push((key, o));
        }
        Ok(out)
    }

    fn is_empty(&self, d: &'a Dictionary, key: &str) -> Result<bool> {
        Ok(match self.get(d, key) {
            None => true,
            Some(v) => self
                .entries(
                    v.as_dictionary()
                        .ok_or_else(|| anyhow!("{key} is not a collection"))?,
                )?
                .is_empty(),
        })
    }

    /// The Core Data settings of an element: each stereotype's properties
    /// by name, with their values.
    fn settings(&self, element: &'a Dictionary) -> Result<BTreeMap<&'a str, Option<&'a Value>>> {
        let mut out = BTreeMap::new();
        if let Some(stereotypes) = self.get(element, "XDBucketForStereotypesstorage") {
            let stereotypes = stereotypes
                .as_dictionary()
                .ok_or_else(|| anyhow!("stereotypes are not a dictionary"))?;
            for (_, s) in self.entries(stereotypes)? {
                for (name, p) in self.entries(self.dict(s, "XDBucketForOwnedAttributesstorage")?)? {
                    let name = name.ok_or_else(|| anyhow!("unnamed stereotype property"))?;
                    out.insert(name, p.get("_default").and_then(|v| self.deref(v)));
                }
            }
        }
        Ok(out)
    }
}

fn setting_bool(s: &BTreeMap<&str, Option<&Value>>, key: &str) -> Option<bool> {
    s.get(key).copied().flatten().and_then(Value::as_boolean)
}

fn setting_int(s: &BTreeMap<&str, Option<&Value>>, key: &str) -> Option<i64> {
    s.get(key)
        .copied()
        .flatten()
        .and_then(|v| v.as_signed_integer())
}

fn unsupported(what: &str) -> anyhow::Error {
    anyhow!("{what} is not supported by banane's momc yet")
}

fn read_elements(v: &Value) -> Result<Vec<Entity>> {
    let top = v
        .as_dictionary()
        .ok_or_else(|| anyhow!("not a keyed archive"))?;
    let objects = top
        .get("$objects")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("not a keyed archive"))?;
    let x = Elements { objects };
    let root = top
        .get("$top")
        .and_then(Value::as_dictionary)
        .and_then(|t| t.get("root"))
        .and_then(|r| x.deref(r))
        .and_then(Value::as_dictionary)
        .ok_or_else(|| anyhow!("archive without a root"))?;
    if x.class(root) != Some("XDPMModel") {
        bail!("not an Xcode 3 Core Data model");
    }
    if x.get(root, "_modelVersionIdentifier").is_some() {
        return Err(unsupported("a model version identifier"));
    }
    if !x.is_empty(root, "_configurationsByName")? {
        return Err(unsupported("a model configuration"));
    }
    let package = x.dict(root, "_xd_rootPackage")?;
    for bucket in [
        "XDBucketForPackagesstorage",
        "XDBucketForInterfacesstorage",
        "XDBucketForDataTypesstorage",
    ] {
        if !x.is_empty(package, bucket)? {
            return Err(unsupported(&format!("a model with {bucket}")));
        }
    }
    let mut entities = Vec::new();
    for (name, e) in x.entries(x.dict(package, "XDBucketForClassesstorage")?)? {
        let name = name.ok_or_else(|| anyhow!("unnamed entity"))?;
        if x.class(e) != Some("XDPMEntity") {
            return Err(unsupported(&format!("model element {:?}", x.class(e))));
        }
        entities.push(read_entity(&x, name, e)?);
    }
    entities.sort_by(|a, b| a.name.cmp(&b.name));
    for e in &entities {
        for r in &e.relationships {
            let dest = entities
                .iter()
                .find(|d| d.name == r.destination)
                .ok_or_else(|| anyhow!("{}.{}: no entity {}", e.name, r.name, r.destination))?;
            if let Some(inv) = &r.inverse {
                if !dest.relationships.iter().any(|d| &d.name == inv) {
                    bail!("{}.{}: no inverse {}.{inv}", e.name, r.name, dest.name);
                }
            }
        }
    }
    Ok(entities)
}

fn read_entity(x: &Elements, name: &str, e: &Dictionary) -> Result<Entity> {
    let what = |s: &str| format!("entity {name}: {s}");
    if !x.is_empty(e, "XDBucketForGeneralizationsstorage")? {
        return Err(unsupported(&what("a parent entity")));
    }
    let s = x.settings(e)?;
    for (k, v) in &s {
        let ok = match *k {
            "XD_PSK_entityClassName" => true,
            "XD_PSK_isAbstract" => v.and_then(Value::as_boolean) == Some(false),
            "XD_PSK_classMapping" => true,
            "XD_PSK_userInfo" | "XD_PSK_fetchRequestsArray" => match v {
                None => true,
                Some(v) => v
                    .as_dictionary()
                    .map(|d| x.entries(d).map(|e| e.is_empty()).unwrap_or(false))
                    .unwrap_or(false),
            },
            _ => false,
        };
        if !ok {
            return Err(unsupported(&what(&format!("setting {k}"))));
        }
    }
    let class_name = s
        .get("XD_PSK_entityClassName")
        .copied()
        .flatten()
        .and_then(Value::as_string)
        .unwrap_or("NSManagedObject")
        .to_string();
    let mut attributes = Vec::new();
    let mut relationships = Vec::new();
    for (pname, p) in x.entries(x.dict(e, "XDBucketForOwnedAttributesstorage")?)? {
        let pname = pname.ok_or_else(|| anyhow!("unnamed property"))?;
        let what = |s: &str| format!("{name}.{pname}: {s}");
        let s = x.settings(p)?;
        if setting_bool(&s, "XD_PPSK_isTransient") != Some(false)
            || setting_bool(&s, "XD_PPSK_isIndexed") != Some(false)
        {
            return Err(unsupported(&what("a transient or indexed property")));
        }
        if setting_bool(&s, "XD_PPSK_isOptional") != Some(true) {
            return Err(unsupported(&what("a required property")));
        }
        let known_common = |k: &str| {
            matches!(
                k,
                "XD_PPSK_isTransient"
                    | "XD_PPSK_isIndexed"
                    | "XD_PPSK_isOptional"
                    | "XD_PPSK_userInfo"
            )
        };
        if let Some(Some(info)) = s.get("XD_PPSK_userInfo") {
            let empty = info
                .as_dictionary()
                .map(|d| x.entries(d).map(|e| e.is_empty()).unwrap_or(false))
                .unwrap_or(false);
            if !empty {
                return Err(unsupported(&what("user info")));
            }
        }
        match x.class(p) {
            Some("XDPMAttribute") => {
                if let Some(k) = s
                    .keys()
                    .find(|k| !known_common(k) && **k != "XD_PAttK_attributeType")
                {
                    return Err(unsupported(&what(&format!("setting {k}"))));
                }
                let kind = setting_int(&s, "XD_PAttK_attributeType")
                    .ok_or_else(|| anyhow!("{}", what("attribute without a type")))?;
                if value_class(kind as u64).is_none() {
                    return Err(unsupported(&what(&format!("attribute type {kind}"))));
                }
                attributes.push(Attribute {
                    name: pname.to_string(),
                    kind: kind as u64,
                });
            }
            Some("XDPMRelationship") => {
                if let Some(k) = s
                    .keys()
                    .find(|k| !known_common(k) && !k.starts_with("XD_PRK_"))
                {
                    return Err(unsupported(&what(&format!("setting {k}"))));
                }
                let target_name = |key: &str| -> Result<Option<String>> {
                    match s.get(key).copied().flatten() {
                        None => Ok(None),
                        Some(v) => {
                            let d = v
                                .as_dictionary()
                                .ok_or_else(|| anyhow!("{key} is not an element"))?;
                            Ok(Some(x.name(d)?.to_string()))
                        }
                    }
                };
                let destination = target_name("XD_PRK_destination")?
                    .ok_or_else(|| anyhow!("{}", what("relationship without a destination")))?;
                let to_many = setting_bool(&s, "XD_PRK_isToMany").unwrap_or(false);
                let min = setting_int(&s, "XD_PRK_minCount").unwrap_or(0);
                let max = setting_int(&s, "XD_PRK_maxCount").unwrap_or(0);
                // Seen: to-one 1/1 and to-many 0/0.
                if (!to_many && (min, max) != (1, 1)) || (to_many && (min, max) != (0, 0)) {
                    return Err(unsupported(&what(&format!(
                        "relationship counts {min}..{max}"
                    ))));
                }
                let delete_rule = setting_int(&s, "XD_PRK_deleteRule").unwrap_or(1);
                if delete_rule != 1 {
                    return Err(unsupported(&what(&format!("delete rule {delete_rule}"))));
                }
                relationships.push(Relationship {
                    name: pname.to_string(),
                    destination,
                    inverse: target_name("XD_PRK_inverseRelationship")?,
                    min,
                    max,
                    delete_rule,
                });
            }
            other => return Err(unsupported(&what(&format!("property {other:?}")))),
        }
    }
    attributes.sort_by(|a, b| a.name.cmp(&b.name));
    relationships.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Entity {
        name: name.to_string(),
        class_name,
        attributes,
        relationships,
    })
}

/// The class of an attribute type's values (NSAttributeType).
fn value_class(kind: u64) -> Option<&'static str> {
    Some(match kind {
        100 | 200 | 300 | 500 | 600 | 800 => "NSNumber",
        400 => "NSDecimalNumber",
        700 => "NSString",
        900 => "NSDate",
        1000 => "NSData",
        _ => return None,
    })
}

/// Writes an NSKeyedArchiver archive.
struct Archiver {
    objects: Vec<Value>,
    classes: HashMap<&'static str, Uid>,
    strings: HashMap<String, Uid>,
}

fn null() -> Uid {
    Uid::new(0)
}

impl Archiver {
    fn new() -> Self {
        Archiver {
            objects: vec![Value::String("$null".into())],
            classes: HashMap::new(),
            strings: HashMap::new(),
        }
    }

    fn reserve(&mut self) -> Uid {
        self.objects.push(Value::Boolean(false));
        Uid::new(self.objects.len() as u64 - 1)
    }

    fn add(&mut self, v: Value) -> Uid {
        let u = self.reserve();
        self.objects[u.get() as usize] = v;
        u
    }

    fn string(&mut self, s: &str) -> Uid {
        if let Some(u) = self.strings.get(s) {
            return *u;
        }
        let u = self.add(Value::String(s.into()));
        self.strings.insert(s.into(), u);
        u
    }

    fn class(&mut self, chain: &[&'static str]) -> Uid {
        if let Some(u) = self.classes.get(chain[0]) {
            return *u;
        }
        let mut d = Dictionary::new();
        d.insert("$classname".into(), Value::String(chain[0].into()));
        d.insert(
            "$classes".into(),
            Value::Array(chain.iter().map(|c| Value::String((*c).into())).collect()),
        );
        let u = self.add(Value::Dictionary(d));
        self.classes.insert(chain[0], u);
        u
    }

    /// Fills a reserved object.
    fn set(&mut self, u: Uid, chain: &[&'static str], fields: Vec<(&str, Value)>) {
        let c = self.class(chain);
        let mut d = Dictionary::new();
        for (k, v) in fields {
            d.insert(k.into(), v);
        }
        d.insert("$class".into(), Value::Uid(c));
        self.objects[u.get() as usize] = Value::Dictionary(d);
    }

    fn object(&mut self, chain: &[&'static str], fields: Vec<(&str, Value)>) -> Uid {
        let u = self.reserve();
        self.set(u, chain, fields);
        u
    }

    fn dictionary(&mut self, chain: &[&'static str], entries: &[(Uid, Uid)]) -> Uid {
        let keys = entries.iter().map(|e| Value::Uid(e.0)).collect();
        let objects = entries.iter().map(|e| Value::Uid(e.1)).collect();
        self.object(
            chain,
            vec![
                ("NS.keys", Value::Array(keys)),
                ("NS.objects", Value::Array(objects)),
            ],
        )
    }

    fn collection(&mut self, chain: &[&'static str], members: &[Uid]) -> Uid {
        let objects = members.iter().map(|m| Value::Uid(*m)).collect();
        self.object(chain, vec![("NS.objects", Value::Array(objects))])
    }

    fn finish(self, root: Uid) -> Result<Vec<u8>> {
        let mut top = Dictionary::new();
        top.insert("root".into(), Value::Uid(root));
        let mut d = Dictionary::new();
        d.insert("$version".into(), Value::Integer(100000.into()));
        d.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        d.insert("$top".into(), Value::Dictionary(top));
        d.insert("$objects".into(), Value::Array(self.objects));
        let mut out = Vec::new();
        Value::Dictionary(d).to_writer_binary(&mut out)?;
        Ok(out)
    }
}

const MUTABLE_DICTIONARY: &[&str] = &["NSMutableDictionary", "NSDictionary", "NSObject"];
const DICTIONARY: &[&str] = &["NSDictionary", "NSObject"];
const MUTABLE_ARRAY: &[&str] = &["NSMutableArray", "NSArray", "NSObject"];
const ARRAY: &[&str] = &["NSArray", "NSObject"];

/// The property flags Xcode writes (`_P`) for an optional, non-transient,
/// non-indexed property, the only kind read so far.
const PROPERTY_FLAGS: u64 = 243;

fn write_mom(entities: &[Entity]) -> Result<Vec<u8>> {
    let mut a = Archiver::new();
    let model = a.reserve();
    let entity_ids: Vec<Uid> = entities.iter().map(|_| a.reserve()).collect();
    let mut relationship_ids: HashMap<(&str, &str), Uid> = HashMap::new();
    for e in entities {
        for r in &e.relationships {
            relationship_ids.insert((&e.name, &r.name), a.reserve());
        }
    }
    let entity_of = |name: &str| -> Uid {
        let i = entities.iter().position(|e| e.name == name).unwrap_or(0);
        entity_ids[i]
    };
    let user_info = a.dictionary(DICTIONARY, &[]);
    let mut by_name = Vec::new();
    for (i, e) in entities.iter().enumerate() {
        let id = entity_ids[i];
        let name = a.string(&e.name);
        by_name.push((name, id));
        let mut properties = Vec::new();
        for at in &e.attributes {
            let n = a.string(&at.name);
            let class = a.string(value_class(at.kind).unwrap_or("NSObject"));
            let p = a.object(
                &[
                    "NSAttributeDescription",
                    "NSPropertyDescription",
                    "NSObject",
                ],
                vec![
                    ("_P", Value::Integer(PROPERTY_FLAGS.into())),
                    ("NSAttributeValueClassName", Value::Uid(class)),
                    ("NSAttributeType", Value::Integer(at.kind.into())),
                    ("NSIsOptional", Value::Boolean(true)),
                    ("NSEntity", Value::Uid(id)),
                    ("NSDefaultValue", Value::Uid(null())),
                    ("NSPropertyName", Value::Uid(n)),
                    ("NSValueTransformerName", Value::Uid(null())),
                    ("NSFlagsKey", Value::Integer(0.into())),
                    ("NSRenamingIdentifier", Value::Uid(n)),
                ],
            );
            properties.push((n, p));
        }
        for r in &e.relationships {
            let n = a.string(&r.name);
            let p = relationship_ids[&(e.name.as_str(), r.name.as_str())];
            let dest = a.string(&r.destination);
            let (inverse, inverse_name) = match &r.inverse {
                Some(inv) => (
                    relationship_ids[&(r.destination.as_str(), inv.as_str())],
                    a.string(inv),
                ),
                None => (null(), null()),
            };
            a.set(
                p,
                &[
                    "NSRelationshipDescription",
                    "NSPropertyDescription",
                    "NSObject",
                ],
                vec![
                    ("_P", Value::Integer(PROPERTY_FLAGS.into())),
                    ("NSDestinationEntity", Value::Uid(entity_of(&r.destination))),
                    ("NSEntity", Value::Uid(id)),
                    ("NSDeleteRule", Value::Integer(r.delete_rule.into())),
                    ("NSInverseRelationship", Value::Uid(inverse)),
                    ("_NSInverseRelationshipName", Value::Uid(inverse_name)),
                    ("NSIsOptional", Value::Boolean(true)),
                    ("NSMaxCount", Value::Integer(r.max.into())),
                    ("NSPropertyName", Value::Uid(n)),
                    ("NSRenamingIdentifier", Value::Uid(n)),
                    ("NSMinCount", Value::Integer(r.min.into())),
                    ("_NSDestinationEntityName", Value::Uid(dest)),
                ],
            );
            properties.push((n, p));
        }
        let properties = a.dictionary(MUTABLE_DICTIONARY, &properties);
        let subentities = a.dictionary(MUTABLE_DICTIONARY, &[]);
        let class_name = a.string(&e.class_name);
        let mut fields = vec![
            ("NSEntityName", Value::Uid(name)),
            ("NSClassNameForEntity", Value::Uid(class_name)),
            ("NSUserInfo", Value::Uid(user_info)),
            ("NSSubentities", Value::Uid(subentities)),
            ("NSVersionHashModifier", Value::Uid(null())),
            ("NSProperties", Value::Uid(properties)),
            ("NSRenamingIdentifier", Value::Uid(name)),
            ("NSManagedObjectModel", Value::Uid(model)),
            ("NSSuperentity", Value::Uid(null())),
        ];
        // Xcode indexes each relationship (the foreign key), and then
        // writes the entity's (empty) compound indexes too.
        if !e.relationships.is_empty() {
            let mut indexes = Vec::new();
            for r in &e.relationships {
                let n = a.string(&r.name);
                let index = a.reserve();
                let element = a.object(
                    &["NSFetchIndexElementDescription", "NSObject"],
                    vec![
                        ("NSPropertyName", Value::Uid(n)),
                        ("NSFetchIndexElementType", Value::Integer(0.into())),
                        ("NSFetchIndexDescription", Value::Uid(index)),
                        ("NSAscending", Value::Boolean(true)),
                    ],
                );
                let elements = a.collection(ARRAY, &[element]);
                a.set(
                    index,
                    &["NSFetchIndexDescription", "NSObject"],
                    vec![
                        ("NSIndexName", Value::Uid(n)),
                        ("NSPartialIndexPredicate", Value::Uid(null())),
                        ("NSIndexElements", Value::Uid(elements)),
                        ("NSEntity", Value::Uid(null())),
                    ],
                );
                indexes.push(index);
            }
            let indexes = a.collection(MUTABLE_ARRAY, &indexes);
            let compound = a.collection(MUTABLE_ARRAY, &[]);
            fields.push(("NSFetchIndexDescriptions", Value::Uid(indexes)));
            fields.push(("NSCompoundIndexes", Value::Uid(compound)));
        }
        a.set(id, &["NSEntityDescription", "NSObject"], fields);
    }
    let all = a.dictionary(MUTABLE_DICTIONARY, &by_name);
    let empty = a.string("");
    let versions = a.collection(&["NSSet", "NSObject"], &[empty]);
    a.set(
        model,
        &["NSManagedObjectModel", "NSObject"],
        vec![
            ("NSEntities", Value::Uid(all)),
            ("CDMCompilerToolVersion", Value::Real(COMPILER_TOOL_VERSION)),
            (
                "CDMCompilerXcodeVersion",
                Value::Integer(COMPILER_XCODE_VERSION.into()),
            ),
            ("NSFetchRequestTemplates", Value::Uid(null())),
            ("NSVersionIdentifiers", Value::Uid(versions)),
        ],
    );
    a.finish(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds an Xcode 3 `elements` archive the way Xcode lays one out,
    /// for one entity with the given attributes (name, type) and to-one
    /// relationships to itself (name, inverse).
    fn elements(
        entity: &str,
        attributes: &[(&str, u64)],
        relationships: &[(&str, Option<&str>)],
    ) -> Value {
        let mut a = Archiver::new();
        let root = a.reserve();
        let package = a.reserve();
        let e = a.reserve();
        let yes = Value::Boolean(true);
        let no = Value::Boolean(false);
        let prop = |a: &mut Archiver, name: &str, v: Value| -> Uid {
            let n = a.string(name);
            let v = a.add(v);
            a.object(
                &["XDUMLPropertyImp", "NSObject"],
                vec![("_name", Value::Uid(n)), ("_default", Value::Uid(v))],
            )
        };
        let stereotype = |a: &mut Archiver, name: &str, props: Vec<(&str, Value)>| -> Uid {
            let mut entries = Vec::new();
            for (k, v) in props {
                let p = prop(a, k, v);
                entries.push((a.string(k), p));
            }
            let storage = a.dictionary(MUTABLE_DICTIONARY, &entries);
            let n = a.string(name);
            a.object(
                &["XDUMLStereotypeImp", "NSObject"],
                vec![
                    ("_name", Value::Uid(n)),
                    ("XDBucketForOwnedAttributesstorage", Value::Uid(storage)),
                ],
            )
        };
        let common = || {
            vec![
                ("XD_PPSK_isTransient", no.clone()),
                ("XD_PPSK_isIndexed", no.clone()),
                ("XD_PPSK_isOptional", yes.clone()),
            ]
        };
        let mut owned = Vec::new();
        let rel_ids: Vec<Uid> = relationships.iter().map(|_| a.reserve()).collect();
        for (name, kind) in attributes {
            let s1 = stereotype(&mut a, "XD_PPropStereotype", common());
            let s2 = stereotype(
                &mut a,
                "XD_PAtt_Stereotype",
                vec![("XD_PAttK_attributeType", Value::Integer((*kind).into()))],
            );
            let k1 = a.string("XD_PPropStereotype");
            let k2 = a.string("XD_PAtt_Stereotype");
            let st = a.dictionary(MUTABLE_DICTIONARY, &[(k1, s1), (k2, s2)]);
            let n = a.string(name);
            let p = a.object(
                &["XDPMAttribute", "NSObject"],
                vec![
                    ("_name", Value::Uid(n)),
                    ("XDBucketForStereotypesstorage", Value::Uid(st)),
                ],
            );
            owned.push((n, p));
        }
        for (i, (name, inverse)) in relationships.iter().enumerate() {
            let mut props = common();
            props.push(("XD_PRK_isToMany", no.clone()));
            props.push(("XD_PRK_minCount", Value::Integer(1.into())));
            props.push(("XD_PRK_maxCount", Value::Integer(1.into())));
            props.push(("XD_PRK_deleteRule", Value::Integer(1.into())));
            let s = stereotype(&mut a, "XD_PRel_Stereotype", props);
            // Point the destination and inverse at real elements.
            let st_storage = a.objects[s.get() as usize].as_dictionary().unwrap()
                ["XDBucketForOwnedAttributesstorage"]
                .as_uid()
                .copied()
                .unwrap();
            let dest_n = a.string("XD_PRK_destination");
            let dest = a.object(
                &["XDUMLPropertyImp", "NSObject"],
                vec![("_name", Value::Uid(dest_n)), ("_default", Value::Uid(e))],
            );
            let mut extra = vec![(dest_n, dest)];
            if let Some(inv) = inverse {
                let j = relationships.iter().position(|r| r.0 == *inv).unwrap();
                let inv_n = a.string("XD_PRK_inverseRelationship");
                let p = a.object(
                    &["XDUMLPropertyImp", "NSObject"],
                    vec![
                        ("_name", Value::Uid(inv_n)),
                        ("_default", Value::Uid(rel_ids[j])),
                    ],
                );
                extra.push((inv_n, p));
            }
            if let Value::Dictionary(d) = &mut a.objects[st_storage.get() as usize] {
                let keys = d.get_mut("NS.keys").unwrap().as_array_mut().unwrap();
                for (k, _) in &extra {
                    keys.push(Value::Uid(*k));
                }
                let objs = d.get_mut("NS.objects").unwrap().as_array_mut().unwrap();
                for (_, o) in &extra {
                    objs.push(Value::Uid(*o));
                }
            }
            let k = a.string("XD_PRel_Stereotype");
            let st = a.dictionary(MUTABLE_DICTIONARY, &[(k, s)]);
            let n = a.string(name);
            a.set(
                rel_ids[i],
                &["XDPMRelationship", "NSObject"],
                vec![
                    ("_name", Value::Uid(n)),
                    ("XDBucketForStereotypesstorage", Value::Uid(st)),
                ],
            );
            owned.push((n, rel_ids[i]));
        }
        let owned = a.dictionary(MUTABLE_DICTIONARY, &owned);
        let generalizations = a.collection(MUTABLE_ARRAY, &[]);
        let class_name = Value::String(entity.into());
        let es = stereotype(
            &mut a,
            "XD_PStereotype",
            vec![
                ("XD_PSK_entityClassName", class_name),
                ("XD_PSK_isAbstract", no.clone()),
            ],
        );
        let k = a.string("XD_PStereotype");
        let est = a.dictionary(MUTABLE_DICTIONARY, &[(k, es)]);
        let n = a.string(entity);
        a.set(
            e,
            &["XDPMEntity", "NSObject"],
            vec![
                ("_name", Value::Uid(n)),
                ("XDBucketForOwnedAttributesstorage", Value::Uid(owned)),
                (
                    "XDBucketForGeneralizationsstorage",
                    Value::Uid(generalizations),
                ),
                ("XDBucketForStereotypesstorage", Value::Uid(est)),
            ],
        );
        let classes = a.dictionary(MUTABLE_DICTIONARY, &[(n, e)]);
        a.set(
            package,
            &["XDModelPackage", "NSObject"],
            vec![("XDBucketForClassesstorage", Value::Uid(classes))],
        );
        a.set(
            root,
            &["XDPMModel", "XDModel", "NSObject"],
            vec![("_xd_rootPackage", Value::Uid(package))],
        );
        let bytes = a.finish(root).unwrap();
        Value::from_reader(std::io::Cursor::new(bytes)).unwrap()
    }

    fn decode(bytes: &[u8]) -> Vec<Value> {
        let v = Value::from_reader(std::io::Cursor::new(bytes)).unwrap();
        v.as_dictionary().unwrap()["$objects"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn of_class<'a>(objects: &'a [Value], class: &str) -> Vec<&'a Dictionary> {
        objects
            .iter()
            .filter_map(Value::as_dictionary)
            .filter(|d| {
                d.get("$class")
                    .and_then(Value::as_uid)
                    .and_then(|u| objects[u.get() as usize].as_dictionary())
                    .and_then(|c| c.get("$classname"))
                    .and_then(Value::as_string)
                    == Some(class)
            })
            .collect()
    }

    #[test]
    fn compiles_attributes() {
        let v = elements("ToDoItem", &[("action", 700), ("due", 900)], &[]);
        let entities = read_elements(&v).unwrap();
        let o = decode(&write_mom(&entities).unwrap());
        assert_eq!(of_class(&o, "NSManagedObjectModel").len(), 1);
        let e = of_class(&o, "NSEntityDescription");
        assert_eq!(e.len(), 1);
        assert!(e[0].get("NSFetchIndexDescriptions").is_none());
        let attrs = of_class(&o, "NSAttributeDescription");
        assert_eq!(attrs.len(), 2);
        assert!(attrs
            .iter()
            .any(|a| a["NSAttributeType"].as_unsigned_integer() == Some(900)));
        assert!(attrs
            .iter()
            .all(|a| a["_P"].as_unsigned_integer() == Some(243)));
    }

    #[test]
    fn compiles_relationships_with_and_without_inverses() {
        let v = elements(
            "Person",
            &[("name", 700)],
            &[
                ("boss", Some("report")),
                ("report", Some("boss")),
                ("friend", None),
            ],
        );
        let entities = read_elements(&v).unwrap();
        let o = decode(&write_mom(&entities).unwrap());
        let rels = of_class(&o, "NSRelationshipDescription");
        assert_eq!(rels.len(), 3);
        let nulls = rels
            .iter()
            .filter(|r| r["NSInverseRelationship"].as_uid().map(|u| u.get()) == Some(0))
            .count();
        assert_eq!(nulls, 1);
        assert_eq!(of_class(&o, "NSFetchIndexDescription").len(), 3);
    }

    #[test]
    fn rejects_unknown_attribute_types() {
        let v = elements("Thing", &[("blob", 1800)], &[]);
        assert!(read_elements(&v).is_err());
    }
}
