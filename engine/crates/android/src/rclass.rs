//! R classes, written as class files without a compiler. The bytes are the same as those of Android's own build,
//! so everything that looks at the classes later (Kotlin, D8, caches) sees no difference.

use crate::error::{Error, Result};
use crate::symbols::{java_name, Table, Type};
use crate::zip;
use std::collections::{BTreeMap, HashMap};

type Classes = Vec<(String, Vec<u8>)>;

/// The R class that a module compiles against: its own resources only, all ids 0.
/// Keep placeholder ids non-final so compilers cannot inline them, even when the linked ids are final.
pub fn compile_jar(package: &str, table: &Table, final_fields: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    package_classes(package, table, final_fields, &mut out)?;
    zip::stored(&out)
}

/// The R classes of the app: one per package, for the app itself, every module and every AAR.
/// `packages` lists the package names with their own resources; a package may come more than once.
/// `app` is the R.txt of the link step and gives the ids. A package without resources gets an empty R class.
/// `final_fields` applies to every linked package, including styleable arrays and indices.
pub fn app_jar(packages: &[(&str, &Table)], app: &Table, final_fields: bool) -> Result<Vec<u8>> {
    let mut order: Vec<&str> = Vec::new();
    let mut merged: HashMap<&str, Vec<&Table>> = HashMap::new();
    for (p, t) in packages {
        let list = merged.entry(p).or_default();
        if list.is_empty() {
            order.push(p);
        }
        list.push(t);
    }
    let mut out = Vec::new();
    for p in order {
        let mut t = merged[p][0].with_ids_of(app);
        for other in &merged[p][1..] {
            t.merge(&other.with_ids_of(app));
        }
        package_classes(p, &t, final_fields, &mut out)?;
    }
    zip::stored(&out)
}

/// The classes of one package as (entry name, bytes): one per type that has resources, then R itself.
pub fn package_classes(package: &str, table: &Table, final_fields: bool, out: &mut Classes) -> Result<()> {
    if package.is_empty() || !package.split('.').all(|p| !p.is_empty() && !p.contains(['/', ';', '[', '\\'])) {
        return Err(Error::new(format!("\"{package}\" is not a valid package name for an R class")));
    }
    let outer = format!("{}/R", package.replace('.', "/"));
    let mut kinds: BTreeMap<Type, Vec<u8>> = BTreeMap::new();
    for (kind, names) in table.values.iter().filter(|v| !v.1.is_empty()) {
        kinds.insert(*kind, type_class(&outer, *kind, final_fields, names));
    }
    if !table.styleables.is_empty() {
        kinds.insert(Type::Styleable, styleable_class(&outer, final_fields, &table.styleables).map_err(|e| Error::new(format!("R class of {package}: {e}")))?);
    }
    let mut c = Class::new(&outer);
    for k in kinds.keys() {
        c.inner_class(&format!("{outer}${}", k.name()), &outer, k.name());
    }
    c.constructor();
    let r = c.finish();
    out.extend(kinds.into_iter().map(|(k, b)| (format!("{outer}${}.class", k.name()), b)));
    out.push((format!("{outer}.class"), r));
    if out.iter().any(|(_, b)| b.is_empty()) {
        return Err(Error::new(format!("the package {package} has more resources of one type than a class file can hold")));
    }
    Ok(())
}

fn type_class(outer: &str, kind: Type, final_fields: bool, names: &BTreeMap<String, u32>) -> Vec<u8> {
    let mut c = Class::new(&format!("{outer}${}", kind.name()));
    c.inner_class(&c.name.clone(), outer, kind.name());
    if kind == Type::Attr {
        c.inner_class("android/R$attr", "android/R", "attr");
    }
    for (n, v) in names {
        c.field(n, "I", Some(*v), final_fields);
    }
    c.constructor();
    c.finish()
}

fn styleable_class(outer: &str, final_fields: bool, styleables: &BTreeMap<String, Vec<(String, u32)>>) -> std::result::Result<Vec<u8>, String> {
    let mut c = Class::new(&format!("{outer}$styleable"));
    let this = c.name.clone();
    c.inner_class(&this, outer, "styleable");
    for (n, children) in styleables {
        c.field(n, "[I", None, final_fields);
        for (i, (child, _)) in children.iter().enumerate() {
            c.field(&format!("{n}_{}", java_name(child)), "I", Some(i as u32), final_fields);
        }
    }
    c.constructor();
    // static { A = new int[] { … }; … }
    let (name, desc) = (c.pool.utf8("<clinit>"), c.pool.utf8("()V"));
    let mut code = Vec::new();
    let mut stack = 0;
    for (n, children) in styleables {
        stack = stack.max(if children.is_empty() { 1 } else { 4 });
        c.push_int(&mut code, children.len() as i32);
        code.extend([188, 10]); // newarray int
        for (i, (child, value)) in children.iter().enumerate() {
            code.push(89); // dup
            c.push_int(&mut code, i as i32);
            match child.strip_prefix("android").filter(|r| *value == 0 && r.starts_with(['.', '_', ':'])) {
                // Only in compile-only classes: the id is left to the platform.
                Some(rest) => {
                    let f = c.pool.member(9, "android/R$attr", &java_name(&rest[1..]), "I");
                    code.push(178); // getstatic
                    code.extend(f.to_be_bytes());
                }
                None => c.push_int(&mut code, *value as i32),
            }
            code.push(79); // iastore
        }
        let f = c.pool.member(9, &this, n, "[I");
        code.push(179); // putstatic
        code.extend(f.to_be_bytes());
    }
    code.push(177); // return
    if code.len() > 65535 {
        return Err(format!("{} styleables with their attributes do not fit into one class file", styleables.len()));
    }
    c.methods.push((9, name, desc, code, stack, 0));
    Ok(c.finish())
}

/// The constants of a class file, each one once, in the order in which they are first used.
#[derive(Default)]
struct Pool {
    bytes: Vec<u8>,
    index: HashMap<(u8, Vec<u8>), u16>,
    next: usize,
}

impl Pool {
    fn add(&mut self, tag: u8, body: Vec<u8>) -> u16 {
        if let Some(&i) = self.index.get(&(tag, body.clone())) {
            return i;
        }
        self.next += 1;
        self.bytes.push(tag);
        self.bytes.extend(&body);
        self.index.insert((tag, body), self.next as u16);
        self.next as u16
    }
    fn utf8(&mut self, s: &str) -> u16 {
        // Class files write characters above U+FFFF as two surrogates and the zero character as two bytes.
        let mut b = vec![0, 0];
        for u in s.encode_utf16() {
            match u {
                1..=0x7f => b.push(u as u8),
                0 | 0x80..=0x7ff => b.extend([0xc0 | (u >> 6) as u8, 0x80 | (u & 0x3f) as u8]),
                _ => b.extend([0xe0 | (u >> 12) as u8, 0x80 | (u >> 6 & 0x3f) as u8, 0x80 | (u & 0x3f) as u8]),
            }
        }
        let len = (b.len() - 2) as u16;
        b[..2].copy_from_slice(&len.to_be_bytes());
        self.add(1, b)
    }
    fn int(&mut self, v: i32) -> u16 {
        self.add(3, v.to_be_bytes().into())
    }
    fn class(&mut self, name: &str) -> u16 {
        let n = self.utf8(name);
        self.add(7, n.to_be_bytes().into())
    }
    /// A field (tag 9) or method (tag 10) of a class.
    fn member(&mut self, tag: u8, class: &str, name: &str, desc: &str) -> u16 {
        let c = self.class(class);
        let (n, d) = (self.utf8(name), self.utf8(desc));
        let nt = self.add(12, [n.to_be_bytes(), d.to_be_bytes()].concat());
        self.add(tag, [c.to_be_bytes(), nt.to_be_bytes()].concat())
    }
}

type Method = (u16, u16, u16, Vec<u8>, u16, u16);

struct Class {
    name: String,
    pool: Pool,
    this: u16,
    object: u16,
    inner: Vec<[u16; 4]>,
    fields: Vec<(u16, u16, u16, Option<u16>)>,
    /// Access, name, descriptor, code, stack and locals.
    methods: Vec<Method>,
}

impl Class {
    fn new(name: &str) -> Class {
        let mut pool = Pool::default();
        let (this, object) = (pool.class(name), pool.class("java/lang/Object"));
        Class { name: name.into(), pool, this, object, inner: vec![], fields: vec![], methods: vec![] }
    }
    fn inner_class(&mut self, name: &str, outer: &str, simple: &str) {
        let e = [self.pool.class(name), self.pool.class(outer), self.pool.utf8(simple), 25];
        self.inner.push(e);
    }
    fn field(&mut self, name: &str, desc: &str, value: Option<u32>, is_final: bool) {
        let (n, d) = (self.pool.utf8(name), self.pool.utf8(desc));
        let v = value.map(|v| self.pool.int(v as i32));
        self.fields.push((if is_final { 25 } else { 9 }, n, d, v));
    }
    fn constructor(&mut self) {
        let (n, d) = (self.pool.utf8("<init>"), self.pool.utf8("()V"));
        let m = self.pool.member(10, "java/lang/Object", "<init>", "()V").to_be_bytes();
        self.methods.push((2, n, d, vec![42, 183, m[0], m[1], 177], 1, 1));
    }
    fn push_int(&mut self, code: &mut Vec<u8>, v: i32) {
        match v {
            -1..=5 => code.push((v + 3) as u8),
            -128..=127 => code.extend([16, v as u8]),
            -32768..=32767 => {
                code.push(17);
                code.extend((v as i16).to_be_bytes());
            }
            _ => match self.pool.int(v) {
                i @ 0..=255 => code.extend([18, i as u8]),
                i => {
                    code.push(19);
                    code.extend(i.to_be_bytes());
                }
            },
        }
    }
    /// The class file, or nothing when it has too many constants or fields.
    fn finish(mut self) -> Vec<u8> {
        let mut b: Vec<u8> = Vec::new();
        let constant = self.fields.iter().any(|f| f.3.is_some()).then(|| self.pool.utf8("ConstantValue"));
        let code_name = self.pool.utf8("Code");
        let inner_name = (!self.inner.is_empty()).then(|| self.pool.utf8("InnerClasses"));
        if self.pool.next > 65534 || self.fields.len() > 65535 {
            return b;
        }
        let u2 = |b: &mut Vec<u8>, v: usize| b.extend((v as u16).to_be_bytes());
        let u4 = |b: &mut Vec<u8>, v: usize| b.extend((v as u32).to_be_bytes());
        b.extend([0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52]); // Java 8
        u2(&mut b, self.pool.next + 1);
        b.extend(&self.pool.bytes);
        u2(&mut b, 49); // public final super
        u2(&mut b, self.this as usize);
        u2(&mut b, self.object as usize);
        u2(&mut b, 0);
        u2(&mut b, self.fields.len());
        for (access, n, d, v) in &self.fields {
            for x in [access, n, d] {
                u2(&mut b, *x as usize);
            }
            u2(&mut b, v.is_some() as usize);
            if let (Some(v), Some(name)) = (v, constant) {
                u2(&mut b, name as usize);
                u4(&mut b, 2);
                u2(&mut b, *v as usize);
            }
        }
        u2(&mut b, self.methods.len());
        for (access, n, d, code, stack, locals) in &self.methods {
            for x in [access, n, d, &1, &code_name] {
                u2(&mut b, *x as usize);
            }
            u4(&mut b, 12 + code.len());
            u2(&mut b, *stack as usize);
            u2(&mut b, *locals as usize);
            u4(&mut b, code.len());
            b.extend(code);
            u4(&mut b, 0); // no handlers, no attributes
        }
        u2(&mut b, inner_name.is_some() as usize);
        if let Some(name) = inner_name {
            u2(&mut b, name as usize);
            u4(&mut b, 2 + 8 * self.inner.len());
            u2(&mut b, self.inner.len());
            for e in &self.inner {
                e.iter().for_each(|x| u2(&mut b, *x as usize));
            }
        }
        b
    }
}
