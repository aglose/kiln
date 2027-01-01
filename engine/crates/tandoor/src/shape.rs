//! What code generators (KSP, Java processors) can see of a source file or a class file, as a hash. If it is unchanged, they need not run again.
//! Not enough to skip a compile: bodies of inline functions and contracts are left out here, but other modules do see them. For that there is Kotlin's own snapshot.
//! Both functions err on the side of "changed": what they do not understand counts in full.
use blake3::{Hash, Hasher};

/// The declarations used by known processors. Block bodies have a written return
/// type or Unit. Expression bodies must have a written type to qualify.
/// A body that declares classes or uses annotations stays in, because some processors look for those.
pub fn kotlin(src: &[u8]) -> Hash {
    kotlin_shape(src, false, |_| {})
}

/// Project processors can report the location of a later symbol. Keep each
/// body's line count, and retain bodies with possible embedded declarations.
pub fn local_ksp(src: &[u8]) -> Hash {
    let Some((text, alias)) = body_alias(src) else {
        return kotlin_shape(src, true, |_| {});
    };
    let mut hidden = false;
    let hash = kotlin_shape(text.as_bytes(), true, |body| {
        hidden |= std::str::from_utf8(body).is_ok_and(|body| names(body).any(|name| name == alias));
    });
    if hidden { hash } else { kotlin_shape(src, true, |_| {}) }
}

// A single alias for a capitalized name cannot introduce an operator
// convention. Retain the exact qualified import. Both spellings must be
// absent from declarations, including inferred types and annotations.
fn body_alias(src: &[u8]) -> Option<(String, &str)> {
    let text = std::str::from_utf8(src).ok()?;
    if !text.contains(" as ") { return None; }
    let (_, imports, rest) = metro_header(text);
    let mut aliases = imports.lines().filter(|line| line.contains(" as "));
    let line = aliases.next()?;
    let (_, name, alias) = metro_import(line)?;
    if aliases.next().is_some() || name == alias || !name.as_bytes()[0].is_ascii_uppercase()
        || !alias.as_bytes()[0].is_ascii_uppercase() || !rest.contains(&format!("{alias}(")) {
        return None;
    }
    // One occurrence of each in the import and just one more use of
    // the alias. The caller checks that use is inside an omitted body.
    let words = names(text);
    if words.clone().filter(|&w| w == name).count() != 1
        || words.filter(|&w| w == alias).count() != 2 { return None; }
    let end = text.len() - rest.len() - imports.len() + imports.find(line)? + line.len();
    let mut normalized = text.to_owned();
    normalized.replace_range(end - alias.len() - " as ".len()..end, "");
    Some((normalized, alias))
}

fn kotlin_shape(src: &[u8], local: bool, mut omitted: impl FnMut(&[u8])) -> Hash {
    let mut h = Hasher::new();
    let (mut i, mut from) = (0, 0);
    while i < src.len() {
        let c = src[i];
        if let Some(e) = skip(src, i) { i = e; continue; }
        if is_word(c) {
            let e = word(src, i);
            if &src[i..e] == b"fun" && (i == 0 || (src[i - 1] != b'.' && src[i - 1] != b'`')) {
                if let Some((a, b)) = body(src, e) {
                    let body = &src[a..b];
                    i = b;
                    if local {
                        if body.contains(&b'@') || body.contains(&b'\r')
                            || body.windows(2).any(|w| w == b"${")
                            || body.split(|&c| !is_word(c)).any(|w| matches!(w, b"fun" | b"contract")) {
                            continue;
                        }
                        h.update(&((a - from) as u64).to_le_bytes());
                        h.update(&(body.iter().filter(|&&c| c == b'\n').count() as u64).to_le_bytes());
                    }
                    omitted(body);
                    h.update(&src[from..a]);
                    h.update(if src[a] == b'=' { b"=..." } else { b"{}" });
                    from = b;
                    continue;
                }
            }
            i = e; continue;
        }
        i += 1;
    }
    h.update(&src[from.min(src.len())..]);
    h.finalize()
}
fn is_word(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 }
/// Every name that a text can use, also in the templates of its strings. Any other search for a name has to use this.
///
/// In code a name ends at an ASCII character, because Kotlin accepts nothing else there. In a string, `$temp°` and `$temp²`
/// use `temp`, while `$tempé` uses `tempé`. Kotlin takes letters and decimal digits of any script, and neither its version of
/// Unicode nor these classes are what Rust's `is_alphanumeric` says. So a name may end before each character that is not
/// ASCII, and this also returns the shorter ones. One too many only means more work. Look them up in an ordered set, which
/// does not read all of a long name.
pub(crate) fn names(text: &str) -> impl Iterator<Item = &str> + Clone {
    text.split(|c: char| c.is_ascii() && !is_word(c as u8)).filter(|run| !run.is_empty()).flat_map(|run| {
        run.char_indices().filter(|&(i, c)| i > 0 && !c.is_ascii()).map(move |(i, _)| &run[..i]).chain([run])
    })
}
fn word(s: &[u8], mut i: usize) -> usize { while i < s.len() && is_word(s[i]) { i += 1 } i }

/// Words, punctuation and literals of a source, without its comments.
pub(crate) fn tokens(text: &str) -> Option<Vec<&str>> {
    let bytes = text.as_bytes();
    let mut tokens = vec![];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() { i += 1; continue; }
        if let Some(end) = skip(bytes, i) {
            if bytes[i] != b'/' { tokens.push(text.get(i..end)?); }
            i = end;
        } else {
            let end = if is_word(bytes[i]) { word(bytes, i) } else { i + 1 };
            tokens.push(text.get(i..end)?);
            i = end;
        }
    }
    Some(tokens)
}
/// Whether a string among the [`tokens`] uses such a name in a template; None for any other token.
fn template(token: &str, wanted: impl Fn(&str) -> bool) -> Option<bool> {
    token.starts_with('"').then(|| token.contains('$') && names(token).any(wanted))
}
pub(crate) fn identifier(s: &str) -> bool { !s.is_empty() && s.bytes().all(is_word) }

/// A fragment can use property delegates but must never implement an
/// interface by delegation. Reject ambiguous declarations and templates.
pub fn only_property_delegates(text: &str) -> bool {
    let Some(tokens) = tokens(text) else { return false };
    for (i, &token) in tokens.iter().enumerate() {
        if token.contains("${") && token.contains("by")
            && (token.contains("object") || token.contains("class")) { return false; }
        if token != "by" { continue; }
        let before = &tokens[..i];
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
        return false;
    }
    true
}

/// Recognize only unambiguous generated "val x: Type by lazy" properties
/// and simple ": Interface by x" supertypes. Give the name of each interface.
/// Other forms require source compilation. Keep punctuation so expressions
/// cannot join tokens.
pub fn delegates(text: &str) -> Option<Vec<String>> {
    let tokens = tokens(text)?;
    if tokens.iter().any(|t| t.starts_with('"') && t.contains("${") && t.as_bytes().split(|&c| !is_word(c)).any(|w| w == b"by")) { return None; }
    let mut delegated = Vec::new();
    for (i, &token) in tokens.iter().enumerate() {
        if token != "by" { continue; }
        let before = &tokens[..i];
        // A directly preceding val/var declaration is an inferred
        // delegated property, never a delegated supertype.
        if matches!(before, [.., "val" | "var", name] if identifier(name)) { continue; }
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
        // Under another name the declaration would not be found by this one.
        if before.windows(2).any(|w| w[0] == "as" && w[1].trim_matches('`') == *target) { return None; }
        delegated.push(target.to_string());
    }
    Some(delegated)
}

/// Names of declared types, including typealiases which leave no class file.
/// Matches in comments or strings add names that nothing declares.
pub fn declared_types(text: &str) -> std::collections::BTreeSet<&str> {
    let b = text.as_bytes();
    ["interface", "typealias", "class", "object"].iter().flat_map(|&keyword| {
        text.match_indices(keyword).filter_map(move |(start, _)| {
            let mut i = start + keyword.len();
            while i < b.len() {
                if b[i].is_ascii_whitespace() { i += 1; }
                else if b[i] == b'/' {
                    if let Some(end) = skip(b, i) { i = end; } else { break; }
                } else { break; }
            }
            if b.get(i) == Some(&b'`') { i += 1; }
            text.get(i..word(b, i)).filter(|name| !name.is_empty())
        })
    }).collect()
}

/// Every name that the headers of the types called `name` could refer to: all
/// words up to the body, and what is imported under another name. More names
/// than there are supertypes do no harm. Also report whether a declaration
/// was found, even when it has no parents. `None`: the source cannot be read.
pub fn header_names<'a>(text: &'a str, name: &str) -> Option<(bool, std::collections::BTreeSet<&'a str>)> {
    let tokens = tokens(text)?;
    let mut present = false;
    let mut names = std::collections::BTreeSet::new();
    for (i, &token) in tokens.iter().enumerate() {
        if matches!(token, "interface" | "typealias" | "class" | "object") {
            if tokens.get(i + 1).is_some_and(|t| t.trim_matches('`') == name) {
                present = true;
                for (before, token) in tokens[i + 1..].iter().zip(&tokens[i + 2..]).take_while(|(_, &t)| t != "{") {
                    let plain = token.trim_matches('`');
                    if identifier(plain) { names.insert(plain); }
                    // A name with a space or a sign is in no index of declared types.
                    else if plain != *token && !matches!(*before, "fun" | "val" | "var") { return None; }
                }
            }
        } else if token == "as" && i > 0 {
            names.insert(tokens[i - 1].trim_matches('`'));
        }
    }
    Some((present, names))
}
/// A source without the functions that no plugin can take for a part of its
/// graph: those with a body and without an annotation. Their modifiers, types and
/// bodies are left out, and so are imports whose name occurs nowhere else.
/// `None`: something in the file is not understood.
pub fn frame(text: &str) -> Option<String> { frame_of(text, false) }

/// With `fragment`, also leave out functions that Metro cannot collect in
/// spite of their annotations, but keep the signatures of those that another
/// file can call. Whoever asks compares the compiled ABI.
fn frame_of(text: &str, fragment: bool) -> Option<String> {
    let (package, imports, kept) = kept(text, fragment)?;
    let tokens = tokens(&kept)?;
    if tokens.contains(&"import") { return None; }
    let mut h = Hasher::new();
    let mut add = |part: &str| { h.update(&(part.len() as u64).to_le_bytes()); h.update(part.as_bytes()); };
    add(package);
    let mut used: Vec<&str> = imports.lines().filter(|line| {
        metro_import(line).is_some_and(|(_, original, local)| original == "*" || tokens.iter().any(|t| template(t, |name| name == local).unwrap_or(t.trim_matches('`') == local)))
    }).collect();
    used.sort_unstable();
    used.into_iter().for_each(&mut add);
    add("");
    tokens.into_iter().for_each(&mut add);
    Some(h.finalize().to_hex()[..32].to_string())
}

/// The package, the imports and what a frame keeps of the rest.
fn kept(text: &str, fragment: bool) -> Option<(&str, &str, String)> {
    let (package, imports, code) = metro_header(text);
    if package.is_empty() { return None; }
    let b = code.as_bytes();
    let mut kept = String::with_capacity(code.len());
    // Where the modifiers before the next word begin, and whether an annotation comes before them.
    let (mut i, mut from, mut start, mut annotated) = (0, 0, None, false);
    while i < b.len() {
        if b[i].is_ascii_whitespace() { i += 1; continue; }
        if let Some(end) = skip(b, i) {
            if b[i] != b'/' { start = None; annotated = false; }
            i = end;
            continue;
        }
        if b[i] == b'@' {
            let at = i;
            i = word(b, i + 1);
            while matches!(b.get(i), Some(b'.' | b':')) { i = word(b, i + 1); }
            let known = fragment && !annotated && FRAGMENT_ANNOTATIONS.contains(&&code[at + 1..i]);
            if b.get(i) == Some(&b'<') { return None; }
            if b.get(i) == Some(&b'(') { i = block(b, i)?; }
            if known { start.get_or_insert(at); } else { (start, annotated) = (None, true); }
            continue;
        }
        if !is_word(b[i]) { i += 1; start = None; annotated = false; continue; }
        let end = word(b, i);
        match &code[i..end] {
            "public" | "private" | "internal" | "protected" | "override" | "open" | "final" | "suspend" | "inline"
            | "operator" | "infix" | "tailrec" => { start.get_or_insert(i); i = end; }
            "fun" => {
                match body(b, end) {
                    Some((open, close)) if !annotated && if fragment { ordinary(&b[end..close]) } else {
                        !b[i..close].contains(&b'@') && !b[i..close].windows(2).any(|w| w == b"${") } => {
                        let head = start.unwrap_or(i);
                        // Another signature changes the ABI as a rule. Do not
                        // spend a partial compile on finding that out.
                        let private = code[head..i].split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "private");
                        kept.push_str(&code[from..if fragment && !private { open } else { head }]);
                        kept.push('\n');
                        from = close;
                        i = close;
                    }
                    _ => i = end,
                }
                start = None;
                annotated = false;
            }
            _ => { i = end; start = None; annotated = false; }
        }
    }
    kept.push_str(&code[from..]);
    Some((package, imports, kept))
}

/// None of these makes a function part of a graph. Each must have its usual
/// meaning, see [`metro_fragment_frame`].
const FRAGMENT_ANNOTATIONS: [&str; 3] = ["Composable", "OptIn", "Suppress"];

/// A function with labels, composable types and templates, but without any
/// other annotation or a declaration hidden in a template.
fn ordinary(function: &[u8]) -> bool {
    let labels = function.iter().enumerate().filter(|(_, &c)| c == b'@').all(|(i, _)|
        i > 0 && is_word(function[i - 1]) || &function[i + 1..word(function, i + 1)] == b"Composable");
    labels && (!function.windows(2).any(|w| w == b"${")
        || !function.split(|&c| !is_word(c)).any(|w| matches!(w, b"class" | b"object" | b"interface" | b"fun")))
}

/// What Metro can take from any other common source of a mixed library: all
/// of it except private functions and the bodies of others, ordinary or
/// composable. Equal frames do not prove an equal ABI, because a type can be
/// inferred. The caller has to compare that. Files that
/// declare or create graphs, supply bindings, belong to an expect/actual pair
/// or declare inline functions always need the whole module.
pub fn metro_fragment_frame(text: &str) -> Option<String> {
    if text.contains('`') || ["createGraph", "createDynamicGraph", "asContribution", "DependencyGraph", "GraphExtension",
        "BindingContainer", "Provides", "Binds", "Multibinds"].iter().any(|word| text.contains(word)) { return None; }
    if tokens(text)?.iter().any(|t| matches!(*t, "expect" | "actual" | "inline" | "external" | "contract")) { return None; }
    let (_, imports, _) = metro_header(text);
    // An annotation is known by its name alone. Exclude anything imported
    // under that name, and require the import of the only one that needs it.
    let mut composable = false;
    for line in imports.lines() {
        let Some((scope, name, local)) = metro_import(line) else { continue };
        if scope == "androidx.compose.runtime" && name == "Composable" && local == name { composable = true; }
        else if FRAGMENT_ANNOTATIONS.contains(&local) { return None; }
    }
    if text.contains("@Composable") && !composable { return None; }
    Some(format!("frame {}", frame_of(text, true)?))
}

/// Kotlin can call these without their name in the source.
pub(crate) fn convention(name: &str) -> bool {
    matches!(name, "plus" | "minus" | "times" | "div" | "rem" | "mod" | "unaryPlus" | "unaryMinus" | "not" | "inc" | "dec"
        | "plusAssign" | "minusAssign" | "timesAssign" | "divAssign" | "remAssign" | "modAssign" | "rangeTo" | "rangeUntil"
        | "contains" | "get" | "set" | "invoke" | "iterator" | "next" | "hasNext" | "compareTo" | "equals"
        | "getValue" | "setValue" | "provideDelegate") || name.starts_with("component")
}

/// Whether a source that has a [`metro_fragment_frame`] can use these functions
/// and properties of a dependency only inside the bodies that the frame leaves
/// out. Then a change of them cannot alter what Metro takes from the file.
pub fn only_in_bodies(text: &str, members: &std::collections::BTreeSet<String>) -> bool {
    let changed = |name: &str| members.contains(name);
    if members.iter().any(|m| !identifier(m) || convention(m)) { return false; }
    let Some((_, imports, kept)) = kept(text, true) else { return false };
    // A second name for one of them would have to be followed.
    if imports.lines().filter_map(metro_import).any(|(_, name, local)| name != local && changed(name)) { return false; }
    let Some(tokens) = tokens(&kept) else { return false };
    tokens.iter().enumerate().all(|(i, token)| {
        if let Some(used) = template(token, changed) { return !used; }
        // A declaration of the same name, or a parameter, is no use of it.
        !changed(token) || i > 0 && matches!(tokens[i - 1], "fun" | "val" | "var")
            || tokens.get(i + 1) == Some(&":") && tokens.get(i + 2) != Some(&":")
    })
}

/// Keep the package and annotation mode fixed on both sides of a Metro
/// fragment edit. The compiler must also report kotlin.Suppress before and
/// after. No imports, plugin entry points, local classes or inline bodies.
pub fn metro_fragment(text: &str) -> Option<String> {
    let (package, imports, _) = metro_header(text);
    if package.is_empty() || !imports.trim().is_empty() || text.contains(['$', '`'])
        || ["inline", "expect", "actual", "metro", "createGraph", "by"].iter().any(|word| text.contains(word)) {
        return None;
    }
    let suppressed = text.contains('@');
    let plain = text.replace(r#"@Suppress("unused")"#, "");
    if plain.contains('@') || !plain.contains("fun ") { return None; }
    let empty = frame(&format!("package {package}\n"))?;
    (frame(&plain)? == empty).then(|| format!("functions {package} {suppressed}"))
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

pub(crate) fn metro_import(line: &str) -> Option<(&str, &str, &str)> {
    let import = line.strip_prefix("import ")?;
    let (path, alias) = import.split_once(" as ").map_or((import, None), |(p, a)| (p, Some(a)));
    let (scope, name) = path.rsplit_once('.')?;
    Some((scope, name, alias.unwrap_or(name)))
}

/// Only split off an unambiguous, complete package and import block.
pub(crate) fn metro_header(text: &str) -> (&str, &str, &str) {
    let mut start = 0;
    while start < text.len() {
        if text.as_bytes()[start].is_ascii_whitespace() { start += 1; continue; }
        if text.as_bytes()[start] == b'/' {
            if let Some(end) = skip(text.as_bytes(), start) { start = end; continue; }
        }
        break;
    }
    let Some((first, rest)) = text[start..].split_once('\n') else { return ("", "", text) };
    let Some(package) = first.strip_prefix("package ") else { return ("", "", text) };
    let simple = |path: &str| path.split('.').all(|part| part.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
    if !simple(package) { return ("", "", text); }
    let mut body = rest;
    loop {
        if let Some(tail) = body.strip_prefix('\n') { body = tail; continue; }
        let Some(line) = body.strip_prefix("import ") else { break };
        let Some((path, tail)) = line.split_once('\n') else { break };
        let valid = if let Some(scope) = path.strip_suffix(".*") {
            simple(scope)
        } else if let Some((target, alias)) = path.split_once(" as ") {
            simple(target) && simple(alias) && !alias.contains('.')
        } else { simple(path) };
        if !valid { return (package, "", rest); }
        body = tail;
    }
    (package, &rest[..rest.len() - body.len()], body)
}

fn metro_key(mut hash: Hasher, text: &str, package: &str, imports: &str, refs: &[(&str, bool)]) -> String {
    let mut direct = std::collections::BTreeMap::new();
    // An operator may be used without spelling its name. Check both
    // spellings because an alias can introduce an operator convention.
    let operator = |name: &str| name.starts_with("component") || matches!(name,
        "get" | "set" | "invoke" | "iterator" | "hasNext" | "next" | "getValue" | "setValue"
        | "provideDelegate" | "contains" | "compareTo" | "equals" | "rangeTo" | "rangeUntil"
        | "plus" | "minus" | "times" | "div" | "rem" | "unaryPlus" | "unaryMinus" | "not" | "inc" | "dec"
        | "plusAssign" | "minusAssign" | "timesAssign" | "divAssign" | "remAssign");
    let plugin = |scope: &str| scope.starts_with("dev.zacsweers.metro") || scope.starts_with("androidx.compose.runtime") || scope.starts_with("javax.inject");
    // A star import can change a declaration without changing its text.
    // Keep graph declarations and plugin imports in the structural hash.
    // For other stars the caller also checks the Kotlin member snapshot.
    let mut stars = Vec::new();
    for line in imports.lines() {
        let Some((scope, original, local)) = metro_import(line) else { continue };
        if plugin(scope) { continue; }
        if original == "*" {
            if scope != package && !scope.starts_with("kotlin") && !scope.starts_with("java") {
                stars.push(scope);
            }
        } else if !operator(original) && !operator(local) {
            direct.insert(local, (line.strip_prefix("import ").unwrap(), 0usize, 0usize));
        }
    }
    // Bound the cross product of changed scopes and observed names.
    if !stars.is_empty() && (stars.len() > 8
        || stars.iter().enumerate().any(|(i, s)| stars[..i].contains(s))
        || text.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w|
            matches!(w, "class" | "object" | "interface" | "typealias" | "const"))
        || text.contains('@') && (!imports.lines().any(|l| l == "import androidx.compose.runtime.Composable")
            || text.split('@').skip(1).any(|tail| !tail.starts_with("Composable ") && !tail.starts_with("Composable\n")))) {
        stars.clear();
    }
    if !direct.is_empty() {
        for (name, call) in refs {
            if *call {
                if let Some(entry) = direct.get_mut(name) { entry.1 += 1; }
            }
        }
        direct.retain(|_, e| e.1 != 0);
        if !direct.is_empty() {
            for word in names(text) {
                if let Some(entry) = direct.get_mut(word) { entry.2 += 1; }
            }
            direct.retain(|_, e| e.2 == e.1 + 1);
        }
    }
    hash.update(b"\0imports\0");
    for line in imports.lines() {
        if !line.is_empty() && !metro_import(line).is_some_and(|(scope, name, local)|
            (name == "*" && stars.contains(&scope)) || direct.contains_key(local)) {
            hash.update(line.as_bytes());
            hash.update(b"\n");
        }
    }
    let mut key = format!("{}:{package},*{}", hash.finalize().to_hex(), stars.join("|"));
    for (name, _) in refs {
        key.push(',');
        key.push_str(direct.get(name).map_or(*name, |e| e.0));
    }
    key
}

// Look ahead without advancing the fingerprint scanner. Modifiers and
// annotations are part of the next declaration and must still be hashed.
fn expression_boundary(mut tail: &str) -> bool {
    let mut prefixed = false;
    loop {
        tail = tail.trim_start();
        if tail.is_empty() || tail.starts_with(['}', ';']) { return !prefixed; }
        let s = tail.as_bytes();
        if tail.starts_with("//") || tail.starts_with("/*") {
            tail = &tail[skip(s, 0).unwrap()..];
            continue;
        }
        prefixed = true;
        if s[0] == b'@' {
            let mut i = 1;
            loop {
                let end = word(s, i);
                if end == i { return false; }
                i = end;
                if s.get(i) != Some(&b'.') { break; }
                i += 1;
            }
            if s.get(i) == Some(&b'(') {
                let Some(end) = block(s, i) else { return false; };
                i = end;
            }
            tail = &tail[i..];
            continue;
        }
        let (token, rest) = tail.split_at(word(s, 0));
        match token {
            "fun" | "class" | "val" | "var" | "interface" | "object" | "typealias" => return true,
            "public" | "private" | "protected" | "internal" | "override" | "suspend" |
            "open" | "abstract" | "final" | "operator" | "infix" | "tailrec" | "external" |
            "const" | "lateinit" | "data" | "sealed" | "enum" | "annotation" | "companion" |
            "inner" | "value" => tail = rest,
            _ => return false,
        }
    }
}

/// Keep declarations and all resolution-relevant tokens. In particular, the
/// general KSP shape alone cannot justify retaining the old plugin lookups.
pub fn metro_bodies(s: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(s).ok()?;
    if ["inline", "expect ", "actual ", "${", "\"\"\"", "`", "\0"].iter().any(|x| text.contains(x)) { return None; }
    let mut hash = Hasher::new();
    hash.update(b"metro-bodies-v5\0");
    // Keep the ordered reference names alongside the structural hash. Equal
    // keys still mean a neutral edit. A changed target needs compiler proof.
    let mut references = Vec::new();
    let (package, imports, rest) = metro_header(text);
    let start = s.len() - rest.len();
    hash.update(&s[..start - imports.len()]);
    let (mut i, mut from) = (start, start);
    while i < s.len() {
        if let Some(end) = skip(s, i) { i = end; continue; }
        if !is_word(s[i]) { i += 1; continue; }
        let start = i;
        i = word(s, i);
        if &s[start..i] != b"fun" { continue; }
        let Some((a, b)) = body(s, i) else { continue; };
        let header = text.get(i..a)?.trim_end();
        i = b;
        if s[a] == b'=' {
            // Do not mistake the first line of a continued expression for
            // the entire body.
            if !expression_boundary(text.get(b..)?) { continue; }
        }
        let contents = text.get(a + 1..if s[a] == b'{' { b - 1 } else { b })?;
        let ret = if s[a] == b'=' { Some(contents.trim()) } else { contents.trim().strip_prefix("return ") };
        if let Some(ops) = ret.and_then(|expr| int_expression(header, expr)) {
            hash.update(&s[from..a + 1]);
            hash.update(&[0, b'I', ops, 0]);
            from = b;
            continue;
        }
        let last = a + 1 + contents.trim_end().len();
        let mut k = a + 1;
        while k < b {
            let pos = k;
            if let Some(end) = skip(s, k) {
                k = end;
                if s[pos] != b'"' || k <= pos + 1 || s[k - 1] != b'"' || s[pos - 1] == b'$' { continue; }
                let value = &s[pos + 1..k - 1];
                if !value.iter().all(|c| (32..=126).contains(c) && !matches!(c,b'\\'|b'"')) { continue; }
                hash.update(&s[from..pos]);
                metro_string(&mut hash, value)?;
            } else if is_word(s[k]) {
                k = word(s, k);
                match &s[pos..k] {
                    b"fun" => return None, // local declarations and defaults
                    b"true" | b"false" => {
                        hash.update(&s[from..pos]);
                        hash.update(b"\0B\0");
                    }
                    b"if" | b"when" | b"while" | b"for" | b"catch" | b"return" | b"throw" | b"super" | b"this" => continue,
                    name if name[0].is_ascii_alphabetic() && name.is_ascii() &&
                        (s.get(k) == Some(&b'(') || (s[pos - 1] == b'.' && k == last)) => {
                        hash.update(&s[from..pos]);
                        hash.update(b"\0ref\0");
                        let direct = s.get(k) == Some(&b'(') && s[pos - 1] != b'.';
                        references.push((text.get(pos..k)?, direct));
                    }
                    _ => continue,
                }
            } else { k += 1; continue; }
            from = k;
        }
    }
    if from == start { return None; }
    hash.update(&s[from..]);
    Some(metro_key(hash, text, package, imports, &references))
}

fn metro_string(hash: &mut Hasher, value: &[u8]) -> Option<()> {
    // Only change the text between simple $name references.
    // Preserve each name, its order and all segment boundaries.
    let mut parts = value.split(|&c| c == b'$');
    let prefix = parts.next()?;
    hash.update(&[0, b'S', u8::from(!prefix.is_empty())]);
    for part in parts {
        let n = word(part, 0);
        if n == 0 || part[0].is_ascii_digit() { return None; }
        hash.update(&part[..n]);
        hash.update(&[0, u8::from(n < part.len())]);
    }
    hash.update(&[0]);
    Some(())
}

/// For a single Int parameter, permit regrouping and repeating the same
/// arithmetic operations. Never discard a call, a different name, an operator
/// kind or a change of numeric type. Integer literals in arbitrary calls can
/// select a different overload and are deliberately left alone.
fn int_expression(header: &str, expr: &str) -> Option<u8> {
    let (_, signature) = header.split_once('(')?;
    let (args, result) = signature.split_once("):")?;
    if result.trim() != "Int" { return None; }
    let param = args.split_once(':').filter(|(_, ty)| ty.trim() == "Int").map(|(name, _)| name.trim());
    let s = expr.as_bytes();
    let (mut i, mut ops, mut depth, mut operand) = (0, 0, 0usize, true);
    while i < s.len() {
        match s[i] {
            b' ' | b'\t' => (),
            b'(' if operand => depth += 1,
            b')' if !operand => depth = depth.checked_sub(1)?,
            b'+' | b'-' | b'*' | b'%' if !operand => {
                ops |= match s[i] { b'+' => 1, b'-' => 2, b'*' => 4, _ => 8 };
                operand = true;
            }
            c if operand && is_word(c) => {
                let end = word(s, i);
                let token = expr.get(i..end)?;
                if Some(token) == param { ops |= 16; }
                else if token.bytes().all(|c| c.is_ascii_digit()) && token.parse::<i32>().is_ok() { ops |= 32; }
                else { return None; }
                operand = false;
                i = end;
                continue;
            }
            _ => return None,
        }
        i += 1;
    }
    (!operand && depth == 0).then_some(ops)
}

/// The *only* edit must be the contents of one ordinary quoted string in
/// a non-inline function body. Keep the quotes, declarations and every
/// other token, including whitespace, identical. No interpolation or escapes.
pub fn string_edit(old: &str, new: &str) -> Option<(String, String)> {
    if old.contains("const") { return None; }
    body_string_edit(old, new)
}

// A single typed top-level val initialized by a call has no constant
// value to inline at use sites. Keep the ordinary declaration hash strict
// for all other consumers, including KSP and Metro.
pub fn initializer_edit(old: &str, new: &str) -> Option<(String, String)> {
    let (_, _, body) = metro_header(old);
    let declaration = body.trim().strip_prefix("val ")?;
    let (name, rhs) = declaration.split_once(':')?;
    let (ty, call) = rhs.split_once('=')?;
    let (callee, arg) = call.trim().strip_suffix(')')?.split_once('(')?;
    if !identifier(name.trim()) || !ty.trim().split('.').all(identifier)
        || !callee.trim().split('.').all(identifier) {
        return None;
    }
    let before = arg.trim().strip_prefix('"')?.strip_suffix('"')?;
    if !plain(before) { return None; }
    let (head, tail) = old.rsplit_once(arg.trim())?;
    let after = new.strip_prefix(head)?.strip_suffix(tail)?.strip_prefix('"')?.strip_suffix('"')?;
    (before != after && plain(after)).then(|| (before.into(), after.into()))
}

fn plain(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| (32..=126).contains(&b) && !matches!(b, b'$' | b'\\' | b'"'))
}

fn body_string_edit(old: &str, new: &str) -> Option<(String, String)> {
    if old == new || ["inline", "expect", "actual", "${", "\"\"\"", "`"].iter().any(|s| old.contains(s)) {
        return None;
    }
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
    let Some((a, b, _)) = changed_constant(old, new) else { return false; };
    let left = a.len() - a.trim_start_matches('\x01').len();
    let right = a.len() - a.trim_end_matches('\x01').len();
    a.trim_matches('\x01') == before && b.trim_matches('\x01') == after
        && b.starts_with(&a[..left]) && b.ends_with(&a[a.len() - right..])
        && b.len() == left + after.len() + right
}

// The caller checks the entire output tree and the changed class's visible
// API. Recover one old literal in memory, then prove the exact old source
// digest and both body checks. An annotation on the class is fine. An edit
// to its arguments or to any other declaration must fail.
pub fn metro_string_edit(current: &str, previous_digest: &str, old_class: &[u8], new_class: &[u8]) -> bool {
    let Some((before, after, string)) = changed_constant(old_class, new_class) else { return false; };
    // The keyword is not a prefix test: an @Inject constructor is common.
    if current.as_bytes().split(|&b| !is_word(b)).any(|w| w == b"const") { return false; }
    let quoted = format!("\"{after}\"");
    let mut matches = current.match_indices(&quoted);
    let Some((at, _)) = matches.next() else { return false; };
    let Some((prefix, method)) = current[..at].strip_suffix("(): String = ").and_then(|s| s.rsplit_once("fun ")) else { return false };
    if matches.next().is_some() || !identifier(method) || prefix.as_bytes().last().is_some_and(|&b| is_word(b))
        || !current[at + quoted.len()..].split('\n').next().unwrap().trim().is_empty() { return false; }
    let mut old = current.to_owned();
    old.replace_range(at + 1..at + 1 + after.len(), before);
    if &blake3::hash(old.as_bytes()).to_hex()[..32] != previous_digest { return false; }
    let Some((a, b)) = body_string_edit(&old, current) else { return false; };
    a == before && b == after && metro_bodies(old.as_bytes()).is_some_and(|key| metro_bodies(current.as_bytes()) == Some(key))
        && single_string_load(old_class, string, method.as_bytes()).is_some()
}

// The first differing pool entry must be a Utf8 followed by its String.
// All other bytes (including the instructions using this entry) must match.
fn changed_constant<'a, 'b>(old: &'a [u8], new: &'b [u8]) -> Option<(&'a str, &'b str, u16)> {
    let mut r = R { b: old, i: 8 };
    let n = usize::from(r.u2().ok()?);
    let mut i = 1;
    while i < n {
        match r.u1().ok()? {
            1 => {
                let start = r.i;
                let len = r.u2().ok()? as usize;
                let text = r.take(len).ok()?;
                if new.get(start..r.i) == Some(&old[start..r.i]) { i += 1; continue; }
                if i + 1 >= n || old[..start] != *new.get(..start)? { return None; }
                let mut next = R { b: new, i: start };
                let size = next.u2().ok()? as usize;
                let candidate = next.take(size).ok()?;
                if old[r.i..] != new[next.i..] || r.u1().ok()? != 8 || usize::from(r.u2().ok()?) != i {
                    return None;
                }
                return Some((std::str::from_utf8(text).ok()?, std::str::from_utf8(candidate).ok()?, (i + 1) as u16));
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

// The byte comparison fixes every index and instruction in both classes.
// A shared constant could still change two methods at once. Require the
// named method to load it and return immediately, and rule out other uses.
fn single_string_load(b: &[u8], string: u16, method: &[u8]) -> Option<()> {
    let mut r = R { b, i: 0 };
    if r.u4().ok()? != 0xcafebabe { return None; }
    r.take(4).ok()?;
    let (utf, pool) = class_pool(&mut r).ok()?;
    let text = (string - 1).to_be_bytes();
    // Only the verified String may reference this Utf8 in the pool.
    for (i, &(tag, p)) in pool.iter().enumerate() {
        if i == usize::from(string) { continue; }
        if matches!(tag, 7 | 8 | 12 | 16 | 19 | 20) && b[p..p + 2] == text
            || tag == 12 && b[p + 2..p + 4] == text { return None; }
    }
    let name = |i: u16| utf.get(usize::from(i)).copied().filter(|s| !s.is_empty() && i != string - 1);
    let [hi, lo] = string.to_be_bytes();
    let narrow = [0x12, lo];
    let wide = [0x13, hi, lo];
    // Attribute references (including ConstantValue and bootstrap arguments)
    // are u2. False matches in opaque data or instruction operands decline.
    let other = |data: &[u8]| data.windows(2).any(|w| w == text || w == [hi, lo]);
    r.take(6).ok()?; // access, this, super
    let interfaces = r.u2().ok()?;
    r.take(2 * usize::from(interfaces)).ok()?;
    let mut found = false;
    for part in ["field", "method", "class"] {
        let count = if part == "class" { 1 } else { r.u2().ok()? };
        for _ in 0..count {
            let target = if part == "class" { false } else {
                r.u2().ok()?;
                let member = name(r.u2().ok()?)?;
                let desc = name(r.u2().ok()?)?;
                part == "method" && member == method && desc == b"()Ljava/lang/String;"
            };
            for _ in 0..r.u2().ok()? {
                let (attr, data) = r.attribute().ok()?;
                if name(attr)? != b"Code" {
                    if other(data) { return None; }
                    continue;
                }
                if part != "method" { return None; }
                let mut code = R { b: data, i: 4 }; // max_stack, max_locals
                let size = code.u4().ok()? as usize;
                let insns = code.take(size).ok()?;
                if target {
                    if found || !((hi == 0 && insns == [0x12, lo, 0xb0]) || insns == [0x13, hi, lo, 0xb0]) { return None; }
                    found = true;
                } else if hi == 0 && insns.windows(2).any(|w| w == narrow) || insns.windows(3).any(|w| w == wide) {
                    return None;
                }
                let handlers = code.u2().ok()?;
                if target && handlers != 0 { return None; }
                code.take(8 * usize::from(handlers)).ok()?;
                for _ in 0..code.u2().ok()? {
                    let (attr, data) = code.attribute().ok()?;
                    if !matches!(name(attr)?, b"LineNumberTable" | b"StackMapTable") && other(data) { return None; }
                }
                if code.i != data.len() { return None; }
            }
        }
    }
    (found && r.i == b.len()).then_some(())
}

fn class_pool<'a>(r: &mut R<'a>) -> Result<(Vec<&'a [u8]>, Vec<(u8, usize)>), String> {
    let n = r.u2()? as usize; let mut utf: Vec<&[u8]> = vec![&[]; n]; let mut at = vec![(0u8, 0usize); n]; let mut k = 1;
    while k < n {
        let t = r.u1()?; at[k] = (t, r.i);
        match t { 1 => { let l = r.u2()? as usize; utf[k] = r.take(l)?; } 3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => { r.take(4)?; } 5 | 6 => { r.take(8)?; k += 1; } 7 | 8 | 16 | 19 | 20 => { r.take(2)?; } 15 => { r.take(3)?; } _ => return Err(format!("unknown constant {t}")) }
        k += 1;
    }
    Ok((utf, at))
}

/// A class file without code, debug information and private members. None for classes that nothing outside their method can name.
pub fn class(b: &[u8]) -> Result<Option<Hash>, String> {
    let mut r = R { b, i: 8 };
    let (utf, at) = class_pool(&mut r)?;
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
    fn attribute(&mut self) -> Result<(u16, &'a [u8]), String> {
        let name = self.u2()?;
        let len = self.u4()? as usize;
        Ok((name, self.take(len)?))
    }
    fn u1(&mut self) -> Result<u8, String> { Ok(self.take(1)?[0]) }
    fn u2(&mut self) -> Result<u16, String> { let s = self.take(2)?; Ok(u16::from_be_bytes([s[0], s[1]])) }
    fn u4(&mut self) -> Result<u32, String> { let s = self.take(4)?; Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]])) }
}

#[cfg(test)]
mod tests {
    use super::kotlin as k;
    #[test]
    fn local_ksp_alias_must_be_confined_to_an_omitted_body() {
        let key = |s: &str| super::local_ksp(s.as_bytes());
        let plain = "package p\nimport x.Widget\nfun make(): Any { return Widget() }";
        let alias = "package p\nimport x.Widget as Box\nfun make(): Any { return Box() }";
        assert_eq!(key(plain), key(alias));
        assert_ne!(key(plain), key(&alias.replace("x.Widget", "y.Widget")));
        assert_ne!(key(plain), key(&alias.replace("x.Widget as Box", "x.*")));
        for tail in ["val v = Box()", "@Box() class C", "fun f() = Box()", "fun f() { @A val v = Box() }",
                     "fun f(): Widget { return Box() }", "fun f(): Box { return Box() }"] {
            let with = format!("package p\nimport x.Widget as Box\n{tail}");
            assert_ne!(key(&with), key(&with.replace(" as Box", "")), "{tail}");
        }
        for (name, alias) in [("Widget", "invoke"), ("get", "Box")] {
            let with = format!("package p\nimport x.{name} as {alias}\nfun f() {{ {alias}() }}");
            assert_ne!(key(&with), key(&with.replace(&format!(" as {alias}"), "")));
        }
    }

    #[test]
    fn local_ksp_preserves_locations_and_possible_declarations() {
        let key = |s: &str| super::local_ksp(s.as_bytes());
        assert_eq!(key("fun f(): Int = 1"), key("fun f(): Int = g(2)"));
        assert_eq!(key("fun f() { a() }"), key("fun f() { val x = b() }"));
        for (a, b) in [
            ("fun f() { a() }\nclass C", "fun f() {\na() }\nclass C"),
            ("fun f() = 1", "fun f() = 2"),
            ("fun f() { @A val x = 1 }", "fun f() { @B val x = 1 }"),
            ("fun f() { fun a() {} }", "fun f() { fun b() {} }"),
            ("fun f() { contract { a() } }", "fun f() { contract { b() } }"),
            (r#"fun f() { "${a()}" }"#, r#"fun f() { "${b()}" }"#),
            ("fun f() { class A }", "fun f() { class B }"),
            ("import a.f\nfun g() { f() }", "import b.f\nfun g() { f() }"),
        ] {
            assert_ne!(key(a), key(b), "{a} vs {b}");
        }
    }

    #[test]
    fn initializer_requires_one_plain_argument_and_an_unchanged_typed_val() {
        use super::initializer_edit;
        let src = "package demo\nimport example.Color\n\nval primary: Color = Color.parse(\"red\")\n";
        assert_eq!(initializer_edit(src, &src.replace("red", "blue")), Some(("red".into(), "blue".into())));
        for bad in [
            src.replace("val ", "const val "),
            src.replace("val ", "inline val "),
            src.replace("val ", "var "),
            src.replace(": Color", ""),
            src.replace("red", "$color"),
            src.replace("red", "red\\n"),
            src.replace("red", "red\", \"green"),
            src.replace("red", "red\" + suffix + \""),
            format!("{src}val secondary = primary"),
            format!("object Theme {{\n{src}}}"),
        ] {
            assert!(initializer_edit(&bad, &bad.replace("red", "blue")).is_none(), "{bad}");
            assert!(initializer_edit(src, &bad.replace("red", "blue")).is_none(), "{bad}");
        }
    }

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

    // A minimal class with one or two methods returning the same pool entry.
    fn literal_class(s: &str, wide: bool, shared: bool, descriptor: &str) -> Vec<u8> {
        let mut b = b"\xca\xfe\xba\xbe\0\0\0=".to_vec();
        let string = if wide { 256u16 } else { 11 };
        b.extend((string + 1).to_be_bytes());
        let utf = |b: &mut Vec<u8>, text: &str| {
            b.push(1);
            b.extend((text.len() as u16).to_be_bytes());
            b.extend(text.as_bytes());
        };
        for name in ["C", "java/lang/Object", "Code", "toString", "stable", descriptor, "unused"] {
            utf(&mut b, name);
        }
        b.extend([7, 0, 1, 7, 0, 2]); // #8 C, #9 Object
        for _ in 11..string { b.extend([3, 0, 0, 0, 0]); }
        utf(&mut b, s);
        b.push(8);
        b.extend((string - 1).to_be_bytes());
        b.extend([0, 33, 0, 8, 0, 9, 0, 0, 0, 0, 0, 1 + u8::from(shared)]);
        let len = if wide { 4 } else { 3 };
        for name in 4..=4 + u8::from(shared) {
            b.extend([0, 1, 0, name, 0, 6, 0, 1, 0, 3, 0, 0, 0, 12 + len]);
            b.extend([0, 1, 0, 1, 0, 0, 0, len]);
            if wide { b.extend([0x13, 1, 0]); } else { b.extend([0x12, 11]); }
            b.extend([0xb0, 0, 0, 0, 0]);
        }
        b.extend([0, 0]);
        b
    }

    #[test]
    fn metro_literal_requires_one_load_in_the_named_string_method() {
        let old = "class C { override fun toString(): String = \"old\"\nfun stable(): String = Flags.VALUE\n}";
        let valid = |src: &str, wide, shared, desc: &str| {
            let digest = blake3::hash(src.as_bytes()).to_hex();
            super::metro_string_edit(&src.replace("old", "edited"), &digest[..32],
                &literal_class("old", wide, shared, desc), &literal_class("edited", wide, shared, desc))
        };
        for wide in [false, true] {
            let desc = "()Ljava/lang/String;";
            assert!(valid(old, wide, false, desc));
            assert!(!valid(old, wide, true, desc));
            assert!(!valid(&old.replace("toString", "other"), wide, false, desc));
            assert!(!valid(old, wide, false, "()Ljava/lang/Object;"));
        }
    }

    #[test]
    fn metro_literal_must_recover_the_whole_source_and_leave_declarations_alone() {
        let class = |s: &str| literal_class(s, false, false, "()Ljava/lang/String;");
        let valid = |old: &str, new: &str, a: &[u8], b: &[u8]| {
            let digest = blake3::hash(old.as_bytes()).to_hex();
            super::metro_string_edit(new, &digest[..32], a, b)
        };
        let (a, b) = (class("old"), class("edited"));
        let old = r#"@Binding class C @Inject constructor() { override fun toString(): String = "old"
}"#;
        let new = old.replace("old", "edited");
        assert!(valid(old, &new, &a, &b));
        assert!(!valid(old, &format!("{new} "), &a, &b));
        assert!(!valid(old, &new, &class("other"), &b));
        assert!(!valid(old, &new, &a, &class("other")));
        assert!(!valid(old, &new, &a, &[b.as_slice(), &[1]].concat()));
        for src in [
            r#"@Binding("old") class C { fun f(): String = "other" }"#,
            r#"fun f() { @Label("old") val n = 1 }"#,
            r#"fun f(x: String = "old") { print(x) }"#,
            r#"inline fun f(): String = "old""#,
            r#"const val TAG = "old""#,
            r#"fun f(): String = "old" + "edited""#,
            r#"fun f(): String = "old $name""#,
        ] {
            assert!(!valid(src, &src.replace("old", "edited"), &a, &b), "{src}");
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
    fn fragments_accept_only_property_delegates() {
        let generated = "import other.Api\nclass Wrapper(x: Api) : Api /* note */ by x {\n\
            val cache: Map<String, Set<Int>> by lazy { emptyMap() } // sort by name\n}";
        assert!(!super::only_property_delegates(generated));
        for src in ["val x by remember { state() }", "var x: String? by mutableStateOf(null)", "var x: Int by d"] {
            assert!(super::only_property_delegates(src), "{src}");
        }
        for src in [
            r#"val text = "sorted by ${key.name}""#,
            "val by = 3; val ok = by == 3",
            "fun read(by: Data) = by.name",
        ] {
            assert!(super::only_property_delegates(src), "{src}");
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
            assert!(!super::only_property_delegates(source), "{source}");
        }
    }

    #[test]
    fn only_simple_delegates_and_typed_lazy_properties_are_classified() {
        use super::{declared_types, delegates, header_names};
        let api = Some(vec!["Api".to_string()]);
        let generated = "import other.Api\nclass Wrapper(x: Api) : Api /* note */ by x {\n\
            val cache: Map<String, Set<Int>> by lazy { emptyMap() } // sort by name\n}";
        assert_eq!(delegates(generated), api);
        assert_eq!(delegates("val repo by lazy { Repo() }"), Some(vec![]));
        assert_eq!(delegates("class W(val x: Api) : Api by x { val n by lazy { 1 } }"), api);
        assert_eq!(delegates("class Wrapper(x: Api): Api by x"), api);
        assert_eq!(delegates("class W(x: Api) : Api by lazy { x }"), api);
        // KotlinPoet still quotes words that were keywords once.
        assert_eq!(delegates("import a.`impl`.Api\nclass W(x: Api) : Api by x"), api);
        for source in [
            "import local.Api as Alias\nclass Wrapper(x: Alias) : Alias by x",
            "class W(x: Api) : Foo, Api by x",
            "class W(x: Api<String>) : Api<String> by x",
            "val x = \"${object : Api by a}\"",
        ] {
            assert_eq!(delegates(source), None, "{source}");
        }
        let declared = |text| declared_types(text).into_iter().collect::<Vec<_>>();
        assert_eq!(declared("interface /* embedded */ `Api`"), ["Api"]);
        assert_eq!(declared("typealias Api = Local"), ["Api"]);
        assert_eq!(declared("interface ApiProvider { fun get(): Api }"), ["ApiProvider"]);
        let names = |text, name| header_names(text, name).unwrap().1.into_iter().collect::<Vec<_>>();
        assert_eq!(names("interface A : B, c.D<E> { val f: F }\ninterface G : H", "A"), ["B", "D", "E", "c"]);
        assert_eq!(names("typealias `A` = `B` // C", "A"), ["B"]);
        assert_eq!(names("import x.Real as B\ninterface A : B {}", "A"), ["B", "Real"]);
        assert!(names("interface A : B {}", "C").is_empty());
    }
    fn same(a: &str, b: &str) { assert_eq!(k(a.as_bytes()), k(b.as_bytes()), "{a}\n{b}"); }
    fn differs(a: &str, b: &str) { assert_ne!(k(a.as_bytes()), k(b.as_bytes()), "{a}\n{b}"); }
    #[test]
    fn a_name_ends_where_kotlin_may_end_it() {
        let uses = |text: &str, name: &str| super::names(text).any(|n| n == name);
        // All checked with the compiler. Rust calls the last four alphanumeric.
        for end in ["°", "€", "…", "»", "\u{200d}", "\u{a0}", "\u{301}", "²", "½", "Ⓐ", "〇"] {
            assert!(uses(&format!("«$temp{end} x»"), "temp"), "{end}");
            assert!(uses(&format!("$größe{end}"), "größe"), "{end}");
            assert!(uses(&format!("${{a.温度}}{end}$temp{end}"), "温度"), "{end}");
        }
        assert!(uses("a + `größe`.b_2", "größe") && uses("x.b_2", "b_2"));
        assert!(!uses("temps + _temp + temp2 + $tem° + ${a}emp", "temp"));
        assert!(!uses("größe", "ße") && !uses("größe", "röße"));
        assert_eq!(super::names("a-bc°d").collect::<Vec<_>>(), ["a", "bc", "bc°d"]);
    }

    #[test]
    fn a_template_outside_a_body_uses_its_name() {
        // What Metro reads of a file, if the import or the dependency changes.
        let frame = |import: &str, text: &str| super::frame(&format!("package a\nimport {import}\n@Named(\"{text}\") class A\n")).unwrap();
        for text in ["$KEY", "$KEY°", "${KEY}²", "x${f(KEY)}"] { assert_ne!(frame("b.KEY", text), frame("c.KEY", text), "{text}"); }
        for text in ["KEY", "$KEYS"] { assert_eq!(frame("b.KEY", text), frame("c.KEY", text), "{text}"); }
        let only = |text: &str| super::only_in_bodies(&format!("package a\nimport b.temp\nclass A {{ val a: String = \"{text}\" }}\n"),
            &["temp".to_string()].into());
        for text in ["$temp°", "«$temp»", "$temp²"] { assert!(!only(text), "{text}"); }
        assert!(only("$temps°") && only("temp°"));
        // An import that only serves calls in bodies can be replaced there. Here the annotation needs it, too.
        let key = |import: &str, text: &str| super::metro_bodies(
            format!("package a\nimport {import}\n@Named(\"{text}\") class A\nfun f(): String {{ return temp() }}\n").as_bytes()).unwrap();
        let hash = |key: String| key.split(':').next().unwrap().to_owned();
        for text in ["$temp", "$temp°", "$temp²"] { assert_ne!(hash(key("b.temp", text)), hash(key("c.temp", text)), "{text}"); }
        assert_eq!(hash(key("b.temp", "x°")), hash(key("c.temp", "x°")));
    }

    #[test]
    fn an_alias_in_a_template_is_another_use() {
        let source = |use_: &str| format!("package p\nimport x.Widget as Box\nval t: String = \"{use_}\"\nfun make(): Any {{ return Box() }}");
        assert!(super::body_alias(source("Box").replace("Box\"", "B\"").as_bytes()).is_some());
        for text in ["$Box", "$Box°", "$Box²"] { assert!(super::body_alias(source(text).as_bytes()).is_none(), "{text}"); }
    }

    #[test]
    fn a_supertype_that_no_index_knows_is_not_skipped() {
        assert!(super::header_names("package a\ninterface Api : `My Base` { }", "Api").is_none());
        let (found, names) = super::header_names("package a\ninterface Api : `Base`, Größe\nfun `a test`() { }", "Api").unwrap();
        assert!(found && names.contains("Base") && names.contains("Größe"));
    }

    #[test]
    fn metro_fragments_keep_the_package_and_exclude_graph_changes() {
        let key = |body| super::metro_fragment(&format!("package example\n{body}"));
        let plain = "fun value(): String = \"hello\"";
        assert!(key(plain).is_some());
        assert_eq!(key(plain), key("private fun next(): Int { return 3 }"));
        assert_ne!(key(plain), super::metro_fragment(&format!("package other\n{plain}")));
        let annotated = key("@Suppress(\"unused\")\npublic fun value(): Int = 1");
        assert!(annotated.is_some() && annotated != key(plain));
        for body in [
            "import a.b\nfun f(): Int = b()", "expect fun f(): Int", "actual fun f(): Int = 1",
            "fun f(): Unit { class Local }", "inline fun f(): Int = 1", "@Inject class Service",
            "fun f(): Graph = dev.zacsweers.metro.createGraph<Graph>()", "@Provides fun f(): Int = 1",
            "fun f(): Int = 1\nclass A", "fun f(): String = \"$value\"",
        ] { assert_eq!(key(body), None, "{body}"); }
    }

    #[test]
    fn metro_fragment_frames_leave_out_bodies_and_keep_what_a_graph_reads() {
        let key = |code: &str| super::metro_fragment_frame(&format!("package a\nimport androidx.compose.runtime.Composable\nimport b.Inject\n{code}"));
        let same = |a: &str, b: &str| { assert!(key(a).is_some(), "{a}"); assert_eq!(key(a), key(b), "{a}\n{b}"); };
        let differs = |a: &str, b: &str| { assert!(key(a).is_some(), "{a}"); assert_ne!(key(a), key(b), "{a}\n{b}"); };
        same("@Inject class A(val b: B) { fun f() { b.c() } }", "@Inject class A(val b: B) { fun f() { b.d() } }");
        same("@Inject class A { fun f() { g { return@g } } }", "@Inject class A { fun f() { g { h(); return@g } } }");
        same("@Composable fun S(c: @Composable () -> Unit) { c() }", "@Composable fun S(c: @Composable () -> Unit) { T(\"${x()}\") { c() } }");
        same("@OptIn(X::class)\n@Composable\nprivate fun S() { a() }", "@OptIn(X::class)\n@Composable\nprivate fun S() { b() }");
        same("class A { fun f() { b() } } // one", "class A { fun f() { b() } } // two");
        differs("@Inject class A(val b: B) { fun f() { } }", "@Inject class A(val b: C) { fun f() { } }");
        differs("class A { fun f() { } }", "@Inject class A { fun f() { } }");
        same("class A { fun f() { g() } }", "class A { fun f() { h() }\n@OptIn(X::class) private suspend fun h() { } }");
        differs("class A { fun f() { } }", "class A { fun f(a: Int) { } }");
        differs("class A { fun f() { } }", "class A { fun f() { }\nfun g() { } }");
        differs("class A { val x = b() }", "class A { val x = c() }");
        differs("class A { init { b() } }", "class A { init { c() } }");
        differs("@Inject @Composable fun S() { a() }", "@Inject @Composable fun S() { b() }");
        differs("@Composable @Inject fun S() { a() }", "@Composable @Inject fun S() { b() }");
        differs("fun f() { @Inject class L }", "fun f() { @Inject class M }");
        differs("fun f() { g(\"${object : X {}}\") }", "fun f() { g(\"${object : Y {}}\") }");
        differs("fun f(@Named(\"a\") s: String) { }", "fun f(@Named(\"b\") s: String) { }");
        for code in ["fun f() { createGraph<G>() }", "@DependencyGraph interface G { fun f() { a() } }", "@Provides fun f(): A { return a() }",
            "expect fun f()", "actual fun f() { }", "inline fun f() { }"] { assert_eq!(key(code), None, "{code}"); }
        for header in ["import b.Inject as Composable", "import b.Composable", "import b.Scope as OptIn", ""] {
            assert_eq!(super::metro_fragment_frame(&format!("package a\n{header}\n@Composable fun S() {{ }}")), None, "{header}");
        }
    }

    #[test]
    fn changed_members_must_stay_inside_bodies() {
        let only = |code: &str, name: &str| super::only_in_bodies(&format!("package a\nimport b.Inject\nimport b.value\nimport b.old as new\n{code}"),
            &std::collections::BTreeSet::from([name.to_owned()]));
        for code in ["fun f(): Int = value()", "@Inject class A(val c: C) { fun f() { c.value() } }", "class A { val x = 1; fun f() { g(\"${value()}\") } }",
            "fun value(): Int = b.value()", "class A(val value: Int, other: Int)", "fun f(value: Int): Int { return value }",
            "class A { private fun f(x: Int = value()) { } }"] { assert!(only(code, "value"), "{code}"); }
        for code in ["fun f() = value()", "class A(val x: Int = value())", "class A { val x = value() }", "fun f(x: Int = value()): Int { return x }",
            "class A { init { value() } }", "@Named(value) class A", "class A { val x = \"${value()}\" }", "class A { val x = \"$value\" }",
            "val x = ::value", "val x = value::class", "class A : B(value())", "val x by value"] { assert!(!only(code, "value"), "{code}"); }
        // Another name for it, a use without any name, and a constructor.
        for name in ["old", "getValue", "plus", "component1", "<init>"] { assert!(!only("fun f(): Int { return 1 }", name), "{name}"); }
    }

    #[test] fn frames_leave_out_ordinary_functions() {
        let f = |code: &str| super::frame(&format!("package a\nimport b.Inject\nimport b.Other\n{code}"));
        let same = |a: &str, b: &str| { assert!(f(a).is_some()); assert_eq!(f(a), f(b), "{a}\n{b}"); };
        let differs = |a: &str, b: &str| assert_ne!(f(a), f(b), "{a}\n{b}");
        same("", "/** new */ private suspend fun x(a: Other? = null): Int = a.b(1)\n");
        same("@Inject class A(b: B) { val c = 1 }", "@Inject class A(b: B) {\n    override fun a(): C { return c { 1 } }\n    val c = 1 }");
        same("class A", "class A\nfun <T : B<T>> T.f(x: Int = g { 1 }): (Int) -> Unit { x() }");
        differs("@Inject class A(b: B)", "@Inject class A(b: B, c: C)");
        differs("fun read(x: Int) { }", "fun read(@Inject x: Int) { }");
        differs("fun read(x: Int) { }", "fun read(x: @Inject Int) { }");
        differs("@Inject class A(b: B)", "class A(b: B)");
        differs("interface A { fun a(): B }", "interface A { fun a(): C }");
        differs("class A { @Provides fun a(): B { return B() } }", "class A { @Provides fun a(): C { return C() } }");
        differs("class A { @Provides private fun a(): B { return B() } }", "class A { @Provides private fun a(): C { return C() } }");
        differs("class A { @a.Provides(\"x\") /* y */ fun a(): B { return B() } }", "class A { }");
        differs("fun a() { }", "fun a() { class Local }");
        differs("fun a() = one()", "fun a() = two()");
        // The import gives the annotation another meaning.
        assert_ne!(super::frame("package a\nimport b.Inject\n@Inject class A"), super::frame("package a\nimport c.Inject\n@Inject class A"));
        assert_ne!(super::frame("package a\nimport b.*\nclass A"), super::frame("package a\nimport c.*\nclass A"));
        assert_eq!(super::frame("package a\nimport b.C\nclass A"), super::frame("package a\nimport d.E\nclass A"));
        assert_eq!(super::frame("class A"), None);
    }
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
