//! The android.jar that tests on this computer run with. In the SDK's own every method throws "Stub!", and much of it is final, so nothing can be mocked.
//! Like Android's build: nothing is final or native here, and every method says that it is not mocked or, if the build file asks for it, returns nothing, zero or false.

use crate::error::{Error, Result};
use crate::zip::{self, Archive};
use std::path::Path;

/// These come with Java itself or with the project's own libraries.
const NOT: [&str; 6] = ["java/", "javax/", "org/xml/", "org/w3c/", "junit/", "org/apache/commons/logging"];

/// The bytes of the jar for tests made from the SDK's `android.jar`.
pub fn jar(from: &Path, defaults: bool, threads: usize) -> Result<Vec<u8>> {
    let a = Archive::open(from)?;
    let skip = |n: &str| n.ends_with('/') || n.starts_with("res/") || n.starts_with("assets/") || n == "AndroidManifest.xml" || n == "resources.arsc" || n.ends_with(".class") && NOT.iter().any(|p| n.starts_with(p));
    let all: Vec<_> = a.entries.iter().filter(|e| !skip(&e.name)).collect();
    let out = crate::par_map(&all, threads, |e| {
        let b = a.read(e)?;
        let b = if e.name.ends_with(".class") { class(&b, defaults).ok_or_else(|| Error::new(format!("{}: {} is not a class file that Tandoor can read", from.display(), e.name)))? } else { b };
        Ok((e.name.clone(), b))
    })?;
    zip::stored(&out)
}

struct Read<'a> { b: &'a [u8], i: usize }
impl<'a> Read<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> { let r = self.b.get(self.i..self.i.checked_add(n)?)?; self.i += n; Some(r) }
    fn u1(&mut self) -> Option<u8> { Some(self.take(1)?[0]) }
    fn u2(&mut self) -> Option<u16> { let s = self.take(2)?; Some(u16::from_be_bytes([s[0], s[1]])) }
    fn u4(&mut self) -> Option<usize> { let s = self.take(4)?; Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize) }
}
/// Constants added at the end of those that are there.
struct More { bytes: Vec<u8>, next: u16 }
impl More {
    fn add(&mut self, tag: u8, body: &[u8]) -> Option<u16> { self.bytes.push(tag); self.bytes.extend(body); let i = self.next; self.next = i.checked_add(1)?; Some(i) }
    fn utf8(&mut self, t: &[u8]) -> Option<u16> { let mut b = u16::try_from(t.len()).ok()?.to_be_bytes().to_vec(); b.extend(t); self.add(1, &b) }
    fn two(&mut self, tag: u8, a: u16, b: u16) -> Option<u16> { self.add(tag, &[a.to_be_bytes(), b.to_be_bytes()].concat()) }
    fn one(&mut self, tag: u8, a: u16) -> Option<u16> { self.add(tag, &a.to_be_bytes()) }
}

const FINAL: u16 = 0x10;
fn class(b: &[u8], defaults: bool) -> Option<Vec<u8>> {
    let mut r = Read { b, i: 8 };
    let count = r.u2()?;
    let mut utf: Vec<&[u8]> = vec![&[]; count as usize];
    let mut refs = vec![0u16; count as usize];
    let mut k = 1;
    while k < count as usize {
        match r.u1()? {
            1 => { let l = r.u2()? as usize; utf[k] = r.take(l)?; }
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => { r.take(4)?; }
            5 | 6 => { r.take(8)?; k += 1; }
            7 => refs[k] = r.u2()?,
            8 | 16 | 19 | 20 => { r.take(2)?; }
            15 => { r.take(3)?; }
            _ => return None,
        }
        k += 1;
    }
    let pool = &b[10..r.i];
    let mut more = More { bytes: vec![], next: count };
    let text = |i: u16| utf.get(i as usize).copied();
    // What every new body needs: the constructor of RuntimeException and the name of the attribute with the code.
    let code_name = more.utf8(b"Code")?;
    let (cls, init, desc) = (more.utf8(b"java/lang/RuntimeException")?, more.utf8(b"<init>")?, more.utf8(b"(Ljava/lang/String;)V")?);
    let error = more.one(7, cls)?;
    let nt = more.two(12, init, desc)?;
    let make = more.two(10, error, nt)?;

    let mut out = Vec::with_capacity(b.len());
    let u2 = |o: &mut Vec<u8>, v: u16| o.extend(v.to_be_bytes());
    let access = r.u2()?;
    let this = r.u2()?;
    let name = String::from_utf8_lossy(text(*refs.get(this as usize)?)?).replace('/', ".");
    let is_enum = access & 0x4000 != 0;
    u2(&mut out, access & !FINAL);
    u2(&mut out, this);
    out.extend(r.take(2)?);
    let n = r.u2()?;
    u2(&mut out, n);
    out.extend(r.take(2 * n as usize)?);
    // Fields: public ones of an object can be set.
    let n = r.u2()?;
    u2(&mut out, n);
    for _ in 0..n {
        let f = r.u2()?;
        u2(&mut out, if f & 1 != 0 && f & 8 == 0 { f & !FINAL } else { f });
        let from = r.i;
        r.take(4)?;
        for _ in 0..r.u2()? { r.take(2)?; let l = r.u4()?; r.take(l)?; }
        out.extend(&b[from..r.i]);
    }
    let n = r.u2()?;
    u2(&mut out, n);
    for _ in 0..n {
        let (f, name_at, desc_at) = (r.u2()?, r.u2()?, r.u2()?);
        let (method, desc) = (text(name_at)?, text(desc_at)?);
        u2(&mut out, f & !(FINAL | 0x100));
        u2(&mut out, name_at);
        u2(&mut out, desc_at);
        let same = f & 0x400 != 0 || is_enum && [&b"<clinit>"[..], b"valueOf", b"values", b"$values"].contains(&method);
        let (mut attributes, mut kept, mut old): (Vec<u8>, u16, Option<&[u8]>) = (vec![], 0, None);
        for _ in 0..r.u2()? {
            let from = r.i;
            let a = r.u2()?;
            let l = r.u4()?;
            let d = r.take(l)?;
            if text(a)? == b"Code" && !same { old = Some(d); } else { attributes.extend(&b[from..r.i]); kept += 1; }
        }
        u2(&mut out, kept + !same as u16);
        if !same {
            let (stack, code) = if method == b"<init>" {
                // The call of the parent's constructor must stay.
                let mut c = Read { b: old?, i: 0 };
                let stack = c.u2()?;
                c.u2()?;
                let l = c.u4()?;
                let code = c.take(l)?;
                (stack, [&code[..after_super(code)?], &[177]].concat())
            } else if defaults || method == b"<clinit>" {
                match desc[desc.iter().position(|&c| c == b')')? + 1] {
                    b'V' => (0, vec![177]),
                    b'J' => (2, vec![9, 173]),
                    b'F' => (1, vec![11, 174]),
                    b'D' => (2, vec![14, 175]),
                    b'L' | b'[' => (1, vec![1, 176]),
                    _ => (1, vec![3, 172]),
                }
            } else {
                let t = more.utf8(format!("Method {} in {name} not mocked. See https://developer.android.com/r/studio-ui/build/not-mocked for details.", String::from_utf8_lossy(method)).as_bytes())?;
                let t = more.one(8, t)?;
                let (e, t, m) = (error.to_be_bytes(), t.to_be_bytes(), make.to_be_bytes());
                // new, dup, ldc_w, invokespecial, athrow
                (3, vec![187, e[0], e[1], 89, 19, t[0], t[1], 183, m[0], m[1], 191])
            };
            u2(&mut out, code_name);
            out.extend((12 + code.len() as u32).to_be_bytes());
            u2(&mut out, stack);
            u2(&mut out, places(desc)? + (f & 8 == 0) as u16);
            out.extend((code.len() as u32).to_be_bytes());
            out.extend(code);
            out.extend([0; 4]); // no handlers, no attributes
        }
        out.extend(attributes);
    }
    let n = r.u2()?;
    u2(&mut out, n);
    for _ in 0..n {
        let from = r.i;
        let a = r.u2()?;
        let l = r.u4()?;
        let d = r.take(l)?;
        if text(a)? == b"InnerClasses" {
            out.extend(&b[from..from + 6]);
            let mut d = d.to_vec();
            for e in d[2..].chunks_exact_mut(8) { let f = u16::from_be_bytes([e[6], e[7]]) & !FINAL; e[6..].copy_from_slice(&f.to_be_bytes()); }
            out.extend(d);
        } else { out.extend(&b[from..r.i]); }
    }
    let mut all = b[..8].to_vec();
    u2(&mut all, more.next);
    all.extend(pool);
    all.extend(more.bytes);
    all.extend(out);
    Some(all)
}
/// How many places the parameters take.
fn places(desc: &[u8]) -> Option<u16> {
    let (mut i, mut n) = (1, 0);
    while *desc.get(i)? != b')' {
        n += if matches!(desc[i], b'J' | b'D') { 2 } else { 1 };
        while *desc.get(i)? == b'[' { i += 1; }
        if desc[i] == b'L' { while *desc.get(i)? != b';' { i += 1; } }
        i += 1;
    }
    Some(n)
}
/// The end of the first call of a constructor. The code before it only puts values on the stack, so there are no jumps to look after.
fn after_super(c: &[u8]) -> Option<usize> {
    let mut i = 0;
    loop {
        i += match *c.get(i)? {
            183 => return (i + 3 <= c.len()).then_some(i + 3),
            0..=15 | 26..=53 | 59..=131 | 133..=152 | 190 | 191 | 194 | 195 => 1,
            16 | 18 | 21..=25 | 54..=58 | 188 => 2,
            17 | 19 | 20 | 132 | 178..=182 | 184 | 187 | 189 | 192 | 193 => 3,
            185 | 186 => 5,
            _ => return None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_places() {
        assert_eq!(places(b"(IJLa/B;[D[[Lx;Z)V"), Some(7));
        assert_eq!(places(b"()V"), Some(0));
    }
    #[test]
    fn finds_the_call_of_the_parent() {
        // aload_0, aconst_null, sipush, invokespecial, new
        assert_eq!(after_super(&[42, 1, 17, 0, 9, 183, 0, 1, 187, 0, 2]), Some(8));
        assert_eq!(after_super(&[42, 177]), None);
    }
}
