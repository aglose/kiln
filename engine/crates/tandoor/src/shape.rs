//! What code generators (KSP, Java processors) can see of a source file or a class file, as a hash. If it is unchanged, they need not run again.
//! Not enough to skip a compile: bodies of inline functions and contracts are left out here, but other modules do see them. For that there is Kotlin's own snapshot.
//! Both functions err on the side of "changed": what they do not understand counts in full.
use blake3::{Hash, Hasher};

/// The declarations used by known processors. Block bodies have a written return
/// type or Unit. Expression bodies must have a written type to qualify.
/// A body that declares classes or uses annotations stays in, because some processors look for those.
pub fn kotlin(src: &[u8]) -> Hash {
    let mut h = Hasher::new();
    let (mut i, mut from) = (0, 0);
    while i < src.len() {
        let c = src[i];
        if let Some(e) = skip(src, i) { i = e; continue; }
        if is_word(c) {
            let e = word(src, i);
            if &src[i..e] == b"fun" && (i == 0 || (src[i - 1] != b'.' && src[i - 1] != b'`')) {
                if let Some((a, b)) = body(src, e) { h.update(&src[from..a]); h.update(if src[a] == b'=' { b"=..." } else { b"{}" }); from = b; i = b; continue; }
            }
            i = e; continue;
        }
        i += 1;
    }
    h.update(&src[from.min(src.len())..]);
    h.finalize()
}
fn is_word(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 }
fn word(s: &[u8], mut i: usize) -> usize { while i < s.len() && is_word(s[i]) { i += 1 } i }

/// Recognize only unambiguous generated "val x: Type by lazy" properties
/// and simple ": ImportedInterface by x" supertypes. Other forms require
/// source compilation. Keep punctuation so expressions cannot join tokens.
pub fn delegated_types(text: &str) -> Option<Vec<String>> {
    delegates(text, false)
}

/// Property delegates such as `var state by remember` do not implement
/// interface methods. Refuse ambiguous or unrecognized declarations.
pub fn only_property_delegates(text: &str) -> bool {
    delegates(text, true).is_some_and(|types| types.is_empty())
}

fn delegates(text: &str, properties: bool) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut tokens = vec![];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() { i += 1; continue; }
        if let Some(end) = skip(bytes, i) {
            if bytes[i] != b'/' {
                let literal = text.get(i..end)?;
                // An interface delegate inside a template requires a class
                // or object declaration inside the same literal.
                if literal.contains("${") && literal.contains("by")
                    && (!properties || literal.contains("object") || literal.contains("class")) { return None; }
                tokens.push(literal);
            }
            i = end;
        } else {
            let end = if is_word(bytes[i]) { word(bytes, i) } else { i + 1 };
            tokens.push(text.get(i..end)?);
            i = end;
        }
    }
    let mut delegated = Vec::new();
    let identifier = |s: &str| !s.is_empty() && s.bytes().all(is_word);
    for (i, &token) in tokens.iter().enumerate() {
        if token != "by" { continue; }
        let before = &tokens[..i];
        if properties {
            // The soft keyword can name a parameter or a local. A
            // supertype delegate has none of these adjacent tokens.
            if before.last() == Some(&"=") || tokens.get(i + 1) == Some(&"=") { continue; }
            // A callable reference (`by ::label`) also starts with a
            // colon. Recognize only a simple parameter declaration.
            if matches!(before.last(), Some(&"(" | &","))
                && matches!(&tokens[i + 1..], [":", ty, ..] if identifier(ty)) { continue; }
            if matches!(before, [.., "val" | "var", name] if identifier(name)) { continue; }
            if matches!(before, [.., "val" | "var", name, ":", ty, "?"] | [.., "val" | "var", name, ":", ty]
                if identifier(name) && identifier(ty)) { continue; }
            return None;
        }
        if tokens.get(i + 1) == Some(&"lazy") {
            if let Some(start) = before.iter().rposition(|&s| s == ":") {
                if let [.., "val" | "var", name] = &before[..start] {
                    if identifier(name) && before[start + 1..].iter().all(|s| identifier(s) || matches!(*s, "." | "<" | ">" | "," | "?")) {
                        continue;
                    }
                }
            }
        }
        let [.., ":", target] = before else { return None };
        if !identifier(target) { return None; }
        let mut path = None;
        for (j, &item) in before.iter().enumerate() {
            if item != "import" { continue; }
            let mut end = j + 1;
            while before.get(end + 1) == Some(&".") { end += 2; }
            let last = before.get(end)?;
            if before.get(end + 1) == Some(&"as") {
                if before.get(end + 2) == Some(target) { return None; }
                continue;
            }
            if last != target { continue; }
            if path.is_some() || end == j + 1 { return None; }
            let parts = before[j + 1..=end].iter().step_by(2).copied().collect::<Vec<_>>();
            if !parts.iter().all(|part| identifier(part)) { return None; }
            path = Some(parts.join("/"));
        }
        delegated.push(path?);
    }
    Some(delegated)
}

/// Catch local shadowing, including typealiases which leave no class file.
/// Extra matches in comments or strings only disable this optimization.
pub fn declares_type(text: &str, name: &str) -> bool {
    if !text.contains(name) { return false; }
    let b = text.as_bytes();
    ["interface", "typealias", "class", "object"].iter().any(|&keyword| {
        text.match_indices(keyword).any(|(start, _)| {
            let mut i = start + keyword.len();
            while i < b.len() {
                if b[i].is_ascii_whitespace() { i += 1; }
                else if b[i] == b'/' {
                    if let Some(end) = skip(b, i) { i = end; } else { break; }
                } else { break; }
            }
            if b.get(i) == Some(&b'`') { i += 1; }
            b.get(i..word(b, i)) == Some(name.as_bytes())
        })
    })
}
/// The end of a comment, string or character at `i`; None if there is none there.
fn skip(s: &[u8], i: usize) -> Option<usize> {
    let r = &s[i..];
    if r.starts_with(b"//") { return Some(r.iter().position(|&c| c == b'\n').map_or(s.len(), |p| i + p)); }
    if r.starts_with(b"/*") {
        let (mut d, mut k) = (1, i + 2);
        while k < s.len() && d > 0 { if s[k..].starts_with(b"/*") { d += 1; k += 2 } else if s[k..].starts_with(b"*/") { d -= 1; k += 2 } else { k += 1 } }
        return Some(k);
    }
    if r.starts_with(b"\"\"\"") {
        let mut k = i + 3;
        while k < s.len() { if s[k..].starts_with(b"\"\"\"") { k += 3; while k < s.len() && s[k] == b'"' { k += 1 } return Some(k); } k = if s[k..].starts_with(b"${") { block(s, k + 1)? } else { k + 1 }; }
        return Some(s.len());
    }
    if r[0] == b'"' {
        let mut k = i + 1;
        while k < s.len() && s[k] != b'"' && s[k] != b'\n' { k = if s[k] == b'\\' { k + 2 } else if s[k..].starts_with(b"${") { block(s, k + 1)? } else { k + 1 }; }
        return Some((k + 1).min(s.len()));
    }
    if r[0] == b'\'' { let mut k = i + 1; while k < s.len() && s[k] != b'\'' && s[k] != b'\n' { k += if s[k] == b'\\' { 2 } else { 1 } } return Some((k + 1).min(s.len())); }
    if r[0] == b'`' { let mut k = i + 1; while k < s.len() && s[k] != b'`' && s[k] != b'\n' { k += 1 } return Some((k + 1).min(s.len())); }
    None
}
/// The end of the bracketed part that starts at `i`.
fn block(s: &[u8], i: usize) -> Option<usize> {
    let (open, close) = match s[i] { b'{' => (b'{', b'}'), b'(' => (b'(', b')'), b'[' => (b'[', b']'), _ => return None };
    let (mut d, mut k) = (0, i);
    while k < s.len() {
        if let Some(e) = skip(s, k) { k = e; continue; }
        if s[k] == open { d += 1 } else if s[k] == close { d -= 1; if d == 0 { return Some(k + 1); } }
        k += 1;
    }
    None
}
/// A simple one-line expression. Stop at a declaration boundary, never across
/// a comment, annotation, lambda, template, unbalanced call or local declaration.
fn expression(s: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start + 1;
    let mut depth = 0usize;
    let mut end = false;
    while i < s.len() {
        match s[i] {
            b'\n' | b'\r' | b';' | b'}' => break,
            b' ' | b'\t' => (),
            b'(' => { depth += 1; end = false; }
            b')' => { depth = depth.checked_sub(1)?; end = true; }
            b',' if depth > 0 => end = false,
            b'.' | b'+' | b'-' | b'*' | b'%' | b'!' | b'?' => end = false,
            b'"' if !s[i..].starts_with(b"\"\"\"") => {
                let e = skip(s, i)?;
                if e <= i + 1 || s[e - 1] != b'"' || s[i..e].contains(&b'$') { return None; }
                i = e;
                end = true;
                continue;
            }
            c if is_word(c) => {
                let e = word(s, i);
                if matches!(&s[i..e], b"object" | b"class" | b"interface" | b"fun" | b"val" | b"var" | b"typealias") { return None; }
                i = e;
                end = true;
                continue;
            }
            _ => return None,
        }
        i += 1;
    }
    (depth == 0 && end).then_some((start, i))
}

/// Where the body of the function starts and ends whose `fun` ends at `i`.
fn body(s: &[u8], mut i: usize) -> Option<(usize, usize)> {
    let mut params = false;
    let mut typed = false;
    // The last character that means something, and whether a line has ended since.
    let (mut last, mut fresh) = (b' ', false);
    while i < s.len() {
        if s[i] == b'\n' { fresh = true; i += 1; continue; }
        if s[i].is_ascii_whitespace() { i += 1; continue; }
        if s[i..].starts_with(b"//") || s[i..].starts_with(b"/*") { i = skip(s, i)?; continue; }
        // A new line that does not go on with the type or the `where` part is the next declaration (`init { … }`, `@A constructor`), so this function has no body.
        let start = is_word(s[i]) || s[i] == b'@';
        if params && fresh && start && !matches!(last, b':' | b',' | b'.' | b'>' | b'<' | b'&') && &s[i..word(s, i)] != b"where" { return None; }
        if params && last == b')' && s[i] == b':' { typed = true; }
        fresh = false; last = s[i];
        if let Some(e) = skip(s, i) { i = e; continue; }
        match s[i] {
            b'(' => { i = block(s, i)?; params = true; last = b')'; }
            b'[' => i = block(s, i)?,
            b'{' if params => {
                let e = block(s, i)?; let mut k = i;
                while k < e {
                    if let Some(x) = skip(s, k) { k = x; continue; }
                    if s[k] == b'@' && !(k > 0 && is_word(s[k - 1])) { return None; }   // `return@label` is no annotation
                    if is_word(s[k]) { let x = word(s, k); if matches!(&s[k..x], b"class" | b"object" | b"interface" | b"typealias") && s[k - 1] != b':' { return None; } k = x; continue; }
                    k += 1;
                }
                return Some((i, e));
            }
            b'=' if typed => return expression(s, i),
            b'=' | b'}' | b'{' | b';' => return None,
            // The next declaration has begun, so this function has no body.
            c if is_word(c) => { let e = word(s, i); if params && matches!(&s[i..e], b"fun" | b"val" | b"var" | b"class" | b"interface" | b"object" | b"init" | b"constructor") { return None; } last = s[e - 1]; i = e; }
            _ => i += 1,
        }
    }
    None
}

/// The *only* edit must be the contents of one ordinary quoted string in
/// a non-inline function body. Keep the quotes, declarations and every
/// other token, including whitespace, identical. No interpolation or escapes.
pub fn string_edit(old: &str, new: &str) -> Option<(String, String)> {
    if old == new || ["inline", "const", "expect", "actual", "${", "\"\"\"", "`"].iter().any(|s| old.contains(s)) {
        return None;
    }
    let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| (32..=126).contains(&b) && !matches!(b, b'$' | b'\\' | b'"'));
    let bytes = old.as_bytes();
    let changed = bytes.iter().zip(new.bytes()).position(|(&a, b)| a != b)?;
    let mut i = 0;
    while i <= changed {
        if let Some(end) = skip(bytes, i) {
            if bytes[i] == b'"' && i < changed && changed < end && bytes.get(end - 1) == Some(&b'"') {
                let before = old.get(i + 1..end - 1)?;
                let after = new.strip_prefix(&old[..i + 1])?.strip_suffix(&old[end - 1..])?;
                if plain(before) && plain(after) && kotlin(bytes) == kotlin(new.as_bytes()) {
                    return Some((before.into(), after.into()));
                }
                return None;
            }
            i = end;
        } else { i += 1; }
    }
    None
}

/// Compare two actual compiler outputs. Only a CONSTANT_Utf8 used as a
/// CONSTANT_String may change. Kotlin also uses strings as recipes for
/// invokedynamic concatenation, with U+0001 placeholders for operands.
/// All indices, instructions, annotations and debug data must match.
pub fn only_string_changed(old: &[u8], new: &[u8], before: &str, after: &str) -> bool {
    fn check(old: &[u8], new: &[u8], before: &[u8], after: &[u8]) -> Option<bool> {
        let mut r = R { b: old, i: 8 };
        let n = usize::from(r.u2().ok()?);
        let mut i = 1;
        while i < n {
            match r.u1().ok()? {
                1 => {
                    let start = r.i;
                    let len = r.u2().ok()? as usize;
                    let text = r.take(len).ok()?;
                    let left = text.iter().take_while(|b| **b == 1).count();
                    let right = text.iter().rev().take_while(|b| **b == 1).count();
                    if len == left + before.len() + right && &text[left..len - right] == before
                        && old[..start] == *new.get(..start)? && i + 1 < n {
                        let mut next = R { b: new, i: start };
                        let size = next.u2().ok()? as usize;
                        let candidate = next.take(size).ok()?;
                        if size == left + after.len() + right && &candidate[left..size - right] == after
                            && candidate[..left] == text[..left] && candidate[size - right..] == text[len - right..]
                            && old[r.i..] == new[next.i..] {
                            return Some(r.u1().ok()? == 8 && usize::from(r.u2().ok()?) == i);
                        }
                    }
                }
                3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => { r.take(4).ok()?; }
                5 | 6 => { r.take(8).ok()?; i += 1; }
                7 | 8 | 16 | 19 | 20 => { r.take(2).ok()?; }
                15 => { r.take(3).ok()?; }
                _ => return None,
            }
            i += 1;
        }
        None
    }
    check(old, new, before.as_bytes(), after.as_bytes()) == Some(true)
}

/// A class file without code, debug information and private members. None for classes that nothing outside their method can name.
pub fn class(b: &[u8]) -> Result<Option<Hash>, String> {
    let mut r = R { b, i: 8 };
    let n = r.u2()? as usize; let mut utf: Vec<&[u8]> = vec![&[]; n]; let mut at = vec![(0u8, 0usize); n]; let mut k = 1;
    while k < n {
        let t = r.u1()?; at[k] = (t, r.i);
        match t { 1 => { let l = r.u2()? as usize; utf[k] = r.take(l)?; } 3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => { r.take(4)?; } 5 | 6 => { r.take(8)?; k += 1; } 7 | 8 | 16 | 19 | 20 => { r.take(2)?; } 15 => { r.take(3)?; } _ => return Err(format!("unknown constant {t}")) }
        k += 1;
    }
    let u = |i: u16| utf.get(i as usize).copied().unwrap_or(&[]);
    // A constant by what it says, not by its number, which moves with every edit.
    let konst = |h: &mut Hasher, i: u16| { let (t, p) = at.get(i as usize).copied().unwrap_or((0, 0)); h.update(&[t]); match t { 1 => { h.update(utf[i as usize]); } 7 | 8 => { h.update(u(u16::from_be_bytes([b[p], b[p + 1]]))); } 3 | 4 => { h.update(&b[p..p + 4]); } 5 | 6 => { h.update(&b[p..p + 8]); } _ => {} } h.update(&[0]); };
    let mut h = Hasher::new();
    h.update(&(r.u2()? & !0x0020).to_be_bytes()); let this = r.u2()?; konst(&mut h, this); konst(&mut h, r.u2()?);
    for _ in 0..r.u2()? { konst(&mut h, r.u2()?); }
    for part in 0..2 {
        let mut all = vec![];
        for _ in 0..r.u2()? {
            let (f, name, desc) = (r.u2()?, r.u2()?, r.u2()?); let mut m = Hasher::new(); m.update(&[part]); m.update(&f.to_be_bytes()); m.update(u(name)); m.update(&[0]); m.update(u(desc)); let hidden = f & 0x0002 != 0;
            for _ in 0..r.u2()? { let an = u(r.u2()?); let l = r.u4()? as usize; let d = r.take(l)?; if !hidden { attr(&mut m, an, d, &utf, &konst)?; } }
            if !hidden { all.push(*m.finalize().as_bytes()); }
        }
        all.sort(); for x in all { h.update(&x); }
    }
    for _ in 0..r.u2()? { let an = u(r.u2()?); let l = r.u4()? as usize; let d = r.take(l)?; if an == b"EnclosingMethod" { return Ok(None); }
        // Of the nested classes listed, only the entry about this class itself says something new: whether it is static, protected or private.
        if an == b"InnerClasses" { let mut r = R { b: d, i: 0 }; for _ in 0..r.u2()? { let (inner, _, _, f) = (r.u2()?, r.u2()?, r.u2()?, r.u2()?); if inner == this { h.update(&f.to_be_bytes()); } } }
        attr(&mut h, an, d, &utf, &konst)?; }
    Ok(Some(h.finalize()))
}
fn attr(h: &mut Hasher, name: &[u8], d: &[u8], utf: &[&[u8]], konst: &dyn Fn(&mut Hasher, u16)) -> Result<(), String> {
    match name {
        b"Code" | b"LineNumberTable" | b"LocalVariableTable" | b"LocalVariableTypeTable" | b"SourceFile" | b"SourceDebugExtension" | b"BootstrapMethods" | b"InnerClasses" | b"NestMembers" | b"NestHost" => {}
        b"ConstantValue" | b"Signature" => { h.update(name); konst(h, u16::from_be_bytes([d[0], d[1]])); }
        b"Exceptions" | b"PermittedSubclasses" => { h.update(name); let mut r = R { b: d, i: 0 }; for _ in 0..r.u2()? { konst(h, r.u2()?); } }
        b"RuntimeVisibleAnnotations" | b"RuntimeInvisibleAnnotations" => { h.update(name); let mut r = R { b: d, i: 0 }; for _ in 0..r.u2()? { annotation(h, &mut r, utf, konst)?; } }
        b"RuntimeVisibleParameterAnnotations" | b"RuntimeInvisibleParameterAnnotations" => { h.update(name); let mut r = R { b: d, i: 0 }; for _ in 0..r.u1()? { h.update(&[1]); for _ in 0..r.u2()? { annotation(h, &mut r, utf, konst)?; } } }
        b"AnnotationDefault" => { h.update(name); element(h, &mut R { b: d, i: 0 }, utf, konst)?; }
        b"MethodParameters" => { h.update(name); let mut r = R { b: d, i: 0 }; for _ in 0..r.u1()? { konst(h, r.u2()?); h.update(&r.u2()?.to_be_bytes()); } }
        // Holds numbers of constants, so it can look changed when it is not; never the other way round.
        _ => { h.update(name); h.update(d); }
    }
    Ok(())
}
fn annotation(h: &mut Hasher, r: &mut R, utf: &[&[u8]], konst: &dyn Fn(&mut Hasher, u16)) -> Result<(), String> {
    let t = r.u2()?;
    // Kotlin's line tables: they change with every edit in the same file.
    if utf.get(t as usize) == Some(&&b"Lkotlin/jvm/internal/SourceDebugExtension;"[..]) { let mut none = Hasher::new(); for _ in 0..r.u2()? { r.u2()?; element(&mut none, r, utf, konst)?; } return Ok(()); }
    konst(h, t); let n = r.u2()?; h.update(&n.to_be_bytes()); for _ in 0..n { konst(h, r.u2()?); element(h, r, utf, konst)?; } Ok(())
}
fn element(h: &mut Hasher, r: &mut R, utf: &[&[u8]], konst: &dyn Fn(&mut Hasher, u16)) -> Result<(), String> {
    let t = r.u1()?; h.update(&[t]);
    match t { b'e' => { konst(h, r.u2()?); konst(h, r.u2()?); } b'@' => annotation(h, r, utf, konst)?, b'[' => { let n = r.u2()?; h.update(&n.to_be_bytes()); for _ in 0..n { element(h, r, utf, konst)?; } } _ => konst(h, r.u2()?) }
    Ok(())
}

/// What a class file says about other classes.
#[derive(Default, Clone)]
pub struct Refs { pub name: String, pub access: u16, /// Classes in its declarations: supertypes, types of members, annotations and their values. Code generators walk along these.
    pub declared: Vec<String>, /// Every text in it that could be the name of a class, also those in code and in annotation values.
    pub mentioned: Vec<String>, /// Its superclass and interfaces.
    pub supers: Vec<String> }
pub fn refs(b: &[u8]) -> Result<Refs, String> {
    let mut r = R { b, i: 8 }; let n = r.u2()? as usize; let mut utf: Vec<&[u8]> = vec![&[]; n]; let mut class = vec![0u16; n]; let mut k = 1;
    while k < n {
        match r.u1()? { 1 => { let l = r.u2()? as usize; utf[k] = r.take(l)?; } 3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => { r.take(4)?; } 5 | 6 => { r.take(8)?; k += 1; } 7 => class[k] = r.u2()?, 8 | 16 | 19 | 20 => { r.take(2)?; } 15 => { r.take(3)?; } t => return Err(format!("unknown constant {t}")) }
        k += 1;
    }
    let text = |i: u16| utf.get(i as usize).map_or("".into(), |x| String::from_utf8_lossy(x).into_owned());
    let named = |i: u16| class.get(i as usize).map_or(String::new(), |&c| text(c));
    let mut out = Refs { access: r.u2()?, ..Default::default() }; out.name = named(r.u2()?); let mut d = vec![named(r.u2()?)];
    for _ in 0..r.u2()? { d.push(named(r.u2()?)); }
    out.supers = d.clone();
    let mut seen = vec![];
    for _ in 0..2 { for _ in 0..r.u2()? { r.u2()?; r.u2()?; seen.push(r.u2()?); for _ in 0..r.u2()? { let a = r.u2()?; let l = r.u4()? as usize; attr_refs(utf.get(a as usize).copied().unwrap_or(&[]), r.take(l)?, &mut seen, &class)?; } } }
    for _ in 0..r.u2()? { let a = r.u2()?; let l = r.u4()? as usize; attr_refs(utf.get(a as usize).copied().unwrap_or(&[]), r.take(l)?, &mut seen, &class)?; }
    for i in seen { names_in(&text(i), &mut d); }
    d.sort(); d.dedup(); out.declared = d;
    let mut m = vec![]; for u in &utf { if let Ok(t) = std::str::from_utf8(u) { if t.len() < 4096 { names_in(t, &mut m); if !t.is_empty() && t.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '/' | '.' | '-')) { m.push(t.replace('.', "/")); } } } }
    m.sort(); m.dedup(); out.mentioned = m; Ok(out)
}
/// The classes in a descriptor or generic signature: `Lcom/a/B<Lc/D;>.E;` holds com/a/B, com/a/B$E and c/D.
fn names_in(t: &str, out: &mut Vec<String>) {
    let b = t.as_bytes(); let mut stack: Vec<String> = vec![]; let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'L' if i == 0 || matches!(b[i - 1], b'(' | b')' | b'[' | b';' | b'<' | b'>' | b':' | b'+' | b'-' | b'*' | b'^') || (b[i - 1].is_ascii_uppercase()) => {
                let e = b[i + 1..].iter().position(|c| matches!(c, b';' | b'<' | b'.')).map_or(b.len(), |p| i + 1 + p); let n = t.get(i + 1..e).unwrap_or("").to_string();
                if n.is_empty() || !n.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '/' | '-')) { i += 1; continue; }
                if e < b.len() { out.push(n.clone()); if b[e] != b';' { stack.push(n); } } i = e; if e < b.len() && b[e] != b'.' { i += 1 }
            }
            b'.' if !stack.is_empty() => { let e = b[i + 1..].iter().position(|c| matches!(c, b';' | b'<' | b'.')).map_or(b.len(), |p| i + 1 + p); let n = format!("{}${}", stack.pop().unwrap(), t.get(i + 1..e).unwrap_or("")); out.push(n.clone()); if e < b.len() && b[e] != b';' { stack.push(n); } i = e.max(i + 1); if e < b.len() && b[e] != b'.' { i = e + 1 } }
            b'>' if b.get(i + 1) == Some(&b';') => { stack.pop(); i += 2; }
            _ => i += 1,
        }
    }
}
fn attr_refs(name: &[u8], d: &[u8], out: &mut Vec<u16>, class: &[u16]) -> Result<(), String> {
    let mut r = R { b: d, i: 0 };
    match name {
        b"Signature" => out.push(r.u2()?),
        b"Exceptions" | b"PermittedSubclasses" => for _ in 0..r.u2()? { let c = r.u2()? as usize; out.push(class.get(c).copied().unwrap_or(0)); },
        b"RuntimeVisibleAnnotations" | b"RuntimeInvisibleAnnotations" => for _ in 0..r.u2()? { ann_refs(&mut r, out)?; },
        b"RuntimeVisibleParameterAnnotations" | b"RuntimeInvisibleParameterAnnotations" => for _ in 0..r.u1()? { for _ in 0..r.u2()? { ann_refs(&mut r, out)?; } },
        b"AnnotationDefault" => el_refs(&mut r, out)?,
        _ => {}
    }
    Ok(())
}
fn ann_refs(r: &mut R, out: &mut Vec<u16>) -> Result<(), String> { out.push(r.u2()?); for _ in 0..r.u2()? { r.u2()?; el_refs(r, out)?; } Ok(()) }
fn el_refs(r: &mut R, out: &mut Vec<u16>) -> Result<(), String> {
    match r.u1()? { b'e' => { out.push(r.u2()?); r.u2()?; } b'c' => out.push(r.u2()?), b'@' => ann_refs(r, out)?, b'[' => for _ in 0..r.u2()? { el_refs(r, out)?; }, _ => { r.u2()?; } } Ok(())
}
struct R<'a> { b: &'a [u8], i: usize }
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> { let s = self.b.get(self.i..self.i + n).ok_or("the class file ends too early")?; self.i += n; Ok(s) }
    fn u1(&mut self) -> Result<u8, String> { Ok(self.take(1)?[0]) }
    fn u2(&mut self) -> Result<u16, String> { let s = self.take(2)?; Ok(u16::from_be_bytes([s[0], s[1]])) }
    fn u4(&mut self) -> Result<u32, String> { let s = self.take(4)?; Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]])) }
}

#[cfg(test)]
mod tests {
    use super::kotlin as k;
    #[test]
    fn strings_must_be_the_only_edit_in_an_ordinary_function_body() {
        use super::string_edit;
        for src in [
            r#"fun show() { render(a + "old" + b) }"#,
            r#"fun show(): String = "old""#,
            r#"fun show() { f { s -> render("old", s) } }"#,
        ] {
            let new = src.replace("old", "new label");
            assert_eq!(string_edit(src, &new), Some(("old".into(), "new label".into())));
            assert!(string_edit(src, &format!("{new} ")).is_none());
            assert!(string_edit(src, &src.replace("old", "$ref")).is_none());
            assert!(string_edit(src, &src.replace("old", "new\\n")).is_none());
            assert!(string_edit(src, &src.replace("old", "new\" + onlyOnJvm() + \"")).is_none());
        }
        for src in [
            r#"inline fun show() { render("old") }"#,
            r#"fun show() { render("old", "old") }"#,
            r#"fun show() { render("old $who") }"#,
            r#"fun show() { render("""old""") }"#,
            r#"fun show() { /* "old" */ }"#,
            r#"fun show(x: String = "old") { render(x) }"#,
            r#"const val LABEL = "old""#,
            r#"@Deprecated("old") fun show() {}"#,
            r#"actual fun show() { render("old") }"#,
            "abstract class C { abstract fun items(): List<String>\ninit { println(\"old\") } }",
            "abstract class C { abstract fun items(): List<String>\nconstructor() { println(\"old\") } }",
        ] {
            assert!(string_edit(src, &src.replace("old", "new")).is_none(), "{src}");
        }
    }

    #[test]
    fn only_a_single_runtime_string_constant_can_change() {
        use super::only_string_changed;
        // Class header and constant-pool entries, followed by opaque bytes.
        let class = |text: &[u8], tag: u8, tail: u8| {
            let mut bytes = b"\xca\xfe\xba\xbe\0\0\0=\0\x03\x01".to_vec();
            bytes.extend((text.len() as u16).to_be_bytes());
            bytes.extend(text);
            bytes.extend([tag, 0, 1, tail]);
            bytes
        };
        for (a, b) in [("old", "new label"), ("\x01old\x01", "\x01new label\x01")] {
            let first = class(a.as_bytes(), 8, 0);
            let second = class(b.as_bytes(), 8, 0);
            assert!(only_string_changed(&first, &second, "old", "new label"));
            for k in 0..second.len() {
                assert!(!only_string_changed(&first, &second[..k], "old", "new label"));
            }
            for (tag, tail) in [(7, 0), (8, 1)] {
                assert!(!only_string_changed(&first, &class(b.as_bytes(), tag, tail), "old", "new label"));
            }
        }
        let first = class(b"old", 7, 0);
        let second = class(b"new", 7, 0);
        assert!(!only_string_changed(&first, &second, "old", "new"));
    }

    #[test]
    fn only_simple_imported_delegates_and_typed_lazy_properties_are_classified() {
        use super::delegated_types;
        let generated = "import other.Api\nclass Wrapper(x: Api) : Api /* note */ by x {\n\
            val cache: Map<String, Set<Int>> by lazy { emptyMap() } // sort by name\n}";
        assert_eq!(delegated_types(generated).unwrap(), ["other/Api"]);
        assert!(!super::only_property_delegates(generated));
        for src in ["val x by remember { state() }", "var x: String? by mutableStateOf(null)", "var x: Int by d"] {
            assert!(super::only_property_delegates(src), "{src}");
            assert!(delegated_types(src).is_none());
        }
        for src in [
            r#"val text = "sorted by ${key.name}""#,
            "val by = 3; val ok = by == 3",
            "fun read(by: Data) = by.name",
        ] {
            assert!(super::only_property_delegates(src), "{src}");
            assert!(delegated_types(src).is_none());
        }
        for source in [
            "class Wrapper(x: Api): Api by x",
            "class Wrapper : Function0<String> by ::label",
            "class Wrapper : Function0<String> by /* note */ ::label",
            "class Wrapper : Function0<String> by // newline\n ::label",
            r#"val x = "outer ${"inner ${object: Api by api}"}""#,
            r#"val x = """outer ${"inner ${object: Function0<String> by /* note */ ::label}"}""""#,
            r#"val x = "outer ${run { class W: Api by a; W() }}""#,
            "import local.Api as Alias\nclass Wrapper(x: Alias) : Alias by x",
            "import x.Api\nimport y.Api\nclass W(x: Api) : Api by x",
            "class W(x: Api) : Foo, Api by x",
            "class W(x: Api) : Api by lazy { x }",
            "val x = object : Api by lazy { x }",
            "class W(x: Api<String>) : Api<String> by x",
            "val x = \"${object : Api by a}\"",
        ] {
            assert_eq!(delegated_types(source), None, "{source}");
            assert!(!super::only_property_delegates(source), "{source}");
        }
        assert!(super::declares_type("interface /* embedded */ `Api`", "Api"));
        assert!(super::declares_type("typealias Api = Local", "Api"));
        assert!(!super::declares_type("interface ApiProvider { fun get(): Api }", "Api"));
    }
    fn same(a: &str, b: &str) { assert_eq!(k(a.as_bytes()), k(b.as_bytes()), "{a}\n{b}"); }
    fn differs(a: &str, b: &str) { assert_ne!(k(a.as_bytes()), k(b.as_bytes()), "{a}\n{b}"); }
    #[test] fn bodies_do_not_count() {
        same("fun a(): Int { return 1 }\nval x = 1", "fun a(): Int { return 2 + b { \"}${c { 1 }}\" } }\nval x = 1");
        same("class A { fun <T : B<T>> T.f(x: Int = g { 1 }): (Int) -> Unit { x() /* } */ } }", "class A { fun <T : B<T>> T.f(x: Int = g { 1 }): (Int) -> Unit { } }");
        same("fun a() { list.forEach { return@forEach } }", "fun a() { }");
        same("fun <T> a(\n x: T,\n): Map<A,\n B>\n where T : X,\n T : Y\n{ 1 }", "fun <T> a(\n x: T,\n): Map<A,\n B>\n where T : X,\n T : Y\n{ 2 }");
        same("fun a() { val c = Foo::class }", "fun a() { }");
    }
    #[test] fn only_simple_expressions_with_written_return_types() {
        same("fun a(): Int = 1", "fun a(): Int = other.number(2 + 3)");
        same("class A { fun a(): String? = \"a\" }", "class A { fun a(): String? = null }");
        differs("fun a() = 1", "fun a() = 2");
        differs("fun a(x: Int) = 1", "fun a(x: Int) = 2");
        differs("fun <T> a(x: T) where T : Number = 1", "fun <T> a(x: T) where T : Number = 2");
        differs("fun a(): Int = 1", "fun a(): Long = 1");
        differs("fun a(x: Int = 1): Int = x", "fun a(x: Int = 2): Int = x");
        differs("fun a(): Int = 1; val x = 1", "fun a(): Int = 2; val x = 2");
        differs("fun a(): Int = 1\n@A fun b() {}", "fun a(): Int = 2\n@B fun b() {}");
        differs("fun a(): Int = @A x", "fun a(): Int = @B x");
        differs("fun a(): Int = run { 1 }", "fun a(): Int = run { 2 }");
        differs("fun a(): Int = f(1", "fun a(): Int = f(2");
        differs("fun a(): String = \"$x\"", "fun a(): String = \"$y\"");
        differs("fun a(): Int = 1", "fun a(): Int { return 1 }");
    }
    #[test] fn names_in_signatures() {
        let f = |t: &str| { let mut v = vec![]; super::names_in(t, &mut v); v };
        assert_eq!(f("(ILa/B;[Lc/D;J)Le/F;"), ["a/B", "c/D", "e/F"]);
        assert_eq!(f("<T:La/B;>La/M<Lb/K;+[Lc/V;>.In<Ld/E;>;Lx/Y<TT;>;"), ["a/B", "a/M", "b/K", "c/V", "a/M$In", "d/E", "x/Y"]);
        assert_eq!(f("La/O.I;Lb/C;"), ["a/O", "a/O$I", "b/C"]);
    }
    #[test] fn everything_else_counts() {
        differs("fun a(): Int { return 1 }", "fun a(): Long { return 1 }");
        differs("fun a() = 1", "fun a() = 2");
        differs("fun a(x: Int = 1) { }", "fun a(x: Int = 2) { }");
        differs("val a = run { 1 }", "val a = run { 2 }");
        differs("@A(1) fun a() { }", "@A(2) fun a() { }");
        differs("fun a() { @B class C }", "fun a() { @B class D }");
        differs("fun a() { object : X { } }", "fun a() { }");
        differs("interface I { fun a()\n fun b() { 1 }\n val c get() { return 1 } }", "interface I { fun a()\n fun b() { 1 }\n val c get() { return 2 } }");
        differs("abstract fun a()\ninit { x(1) }", "abstract fun a()\ninit { x(2) }");
        differs("abstract fun a(): Int\n@A constructor(x: Int) { x(1) }", "abstract fun a(): Int\n@A constructor(x: Int) { x(2) }");
        differs("fun interface F { fun a(): Int }", "fun interface F { fun a(): Long }");
        differs("fun a() { \" }", "fun a() { \"x }");
    }
}
