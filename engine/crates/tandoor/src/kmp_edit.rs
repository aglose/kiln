//! Compile only the changed or added files of a multiplatform library, next to the classes of the others.
//!
//! Only for files with nothing but ordinary top-level functions and properties, in a JVM library whose sources are
//! all common. Such a declaration reaches another file by its name alone. So every file that contains a changed name
//! as a word is compiled too, and has to be as plain as the edited one. Whatever this does not cover needs the
//! whole module: types and their hierarchies, `expect` and `actual`, inline bodies, constants, annotations, delegates
//! and names that Kotlin finds by convention.
use crate::{
    engine::{hash, s, Engine, Rec, Res},
    files::{err, put, remove, unique},
    shape::{self, convention, identifier, metro_header, metro_import, tokens},
    worker::Msg,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Marks the record of a step whose classes and lookups are those of a whole compile, followed by a digest of the lookups.
const MARK: &str = "plain-v1";

/// What other files can see of a plain source: its package, then a line for each declaration with the name and a hash
/// of all but the body. With `?` the type is inferred, so that it can change with any other declaration.
/// `None` if the source has anything else in it.
pub fn frame(text: &str) -> Option<String> {
    let (package, imports, code) = metro_header(text);
    if package.is_empty() || text.contains('`') { return None; }
    let all = tokens(code)?;
    let mut depth = 0usize;
    // Where each declaration starts, and its keyword.
    let mut starts = vec![];
    for (i, &t) in all.iter().enumerate() {
        match t {
            "{" | "(" | "[" => depth += 1,
            "}" | ")" | "]" => depth = depth.checked_sub(1)?,
            "@" | "import" | "typealias" | "interface" | "object" | "by" | "inline" | "const" | "operator" | "expect" | "actual"
                | "external" | "contract" | "context" | "lateinit" => return None,
            // A reference to a class is no declaration.
            "class" if i == 0 || all[i - 1] != ":" => return None,
            "fun" | "val" | "var" if depth == 0 => {
                // An expression, or a function of a type in parentheses.
                if all.get(i + 1) == Some(&"(") { return None; }
                let mut first = i;
                while first > 0 && matches!(all[first - 1], "public" | "private" | "internal" | "suspend" | "tailrec" | "infix") { first -= 1; }
                starts.push((first, i));
            }
            _ if t.starts_with('"') && t.contains("${") && shape::names(t)
                .any(|w| matches!(w, "class" | "interface" | "object" | "fun" | "by")) => return None,
            _ => (),
        }
    }
    if depth != 0 || starts.first()?.0 != 0 { return None; }
    let mut lines = vec![package.to_owned()];
    for (n, &(first, keyword)) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map_or(all.len(), |next| next.0);
        let (name, head, typed) = head(&all[keyword..end])?;
        if !identifier(name) || convention(name) { return None; }
        let seen = &all[first..keyword + head];
        // The same type can come from another import.
        let from = imports.lines().filter(|l| metro_import(l).is_none_or(|(_, _, local)| local == "*" || seen.iter().any(|t| shape::names(t).any(|n| n == local))));
        lines.push(format!("{}{name} {}", if typed { "" } else { "?" }, hash(from.chain([""]).chain(seen.iter().copied()))));
    }
    Some(lines.join("\n"))
}

/// The name of a declaration, how many of its tokens others can see, and whether these include its type.
fn head<'a>(t: &[&'a str]) -> Option<(&'a str, usize, bool)> {
    let mut depth = 0usize;
    if t[0] != "fun" {
        // No extension, type parameter or accessor: those need a closer look.
        let name = *t.get(1)?;
        let typed = match *t.get(2)? { ":" => true, "=" => false, _ => return None };
        let mut value = None;
        for (i, token) in t.iter().enumerate() {
            match *token {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => depth -= 1,
                "get" | "set" if depth == 0 => return None,
                "=" if depth == 0 && value.is_none() => value = Some(i),
                _ => (),
            }
        }
        return Some((name, if typed { value? } else { t.len() }, typed));
    }
    let (mut name, mut after, mut angles) = (None, 0, 0usize);
    for (i, token) in t.iter().enumerate() {
        match *token {
            "<" if depth == 0 && name.is_none() => angles += 1,
            ">" if depth == 0 && name.is_none() && t[i - 1] != "-" => angles = angles.checked_sub(1)?,
            "(" if depth == 0 && angles == 0 && name.is_none() => { name = Some(t[i - 1]); depth += 1; }
            "{" if depth == 0 => return Some((name?, i, true)),
            "=" if depth == 0 => {
                let typed = t.get(after) == Some(&":");
                return Some((name?, if typed { i } else { t.len() }, typed));
            }
            "{" | "(" | "[" => depth += 1,
            "}" | ")" | "]" => {
                depth -= 1;
                if depth == 0 && name.is_some() && after == 0 { after = i + 1; }
            }
            _ => (),
        }
    }
    None
}

fn read(file: &str, r: &Rec) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    (&blake3::hash(text.as_bytes()).to_hex()[..32] == r.files.get(file)?).then_some(text)
}

/// The [`frame`] of each plain source.
pub fn frames(r: &Rec, old: Option<&Rec>) -> BTreeMap<String, String> {
    r.files.iter().filter_map(|(file, digest)| {
        let known = old.filter(|o| o.files.get(file) == Some(digest));
        let frame = if known.is_some_and(|o| o.gives.first().is_some_and(|m| m == MARK)) { known?.frames.get(file)?.clone() }
            else { frame(&read(file, r)?)? };
        Some((file.clone(), frame))
    }).collect()
}

/// Whether Kotlin writes the same about the declarations of this source when it reads them from a class file. It does not
/// for a type with the names of its parameters, such as `(a: Int) -> Unit`, when another type is inferred from it, nor for
/// one with a class as the argument of an annotation, such as `@A(B::class) Int`. And a class file has the expansion of a
/// type alias, but not the other aliases in it, which the whole compiler looks up.
fn same_as_class(text: &str) -> bool {
    let Some(all) = tokens(text) else { return false };
    let mut open = vec![];
    // Whether the parentheses that were closed last have a name with a type in them.
    let mut named = false;
    for (i, &t) in all.iter().enumerate() {
        match t {
            "typealias" => return false,
            "@" if names_class_for_type(&all, i) => return false,
            "(" | "{" | "[" => open.push(false),
            ")" | "}" | "]" => named = open.pop().unwrap_or(true),
            ":" if i > 0 && (identifier(all[i - 1]) || all[i - 1].starts_with('`')) => if let Some(last) = open.last_mut() { *last = true; },
            "-" if named && all[i - 1] == ")" && all.get(i + 1) == Some(&">") => return false,
            _ => (),
        }
    }
    true
}

/// Whether annotations have a class among their arguments and may belong to a type. They do not before a declaration
/// (optional modifiers ending at a hard keyword, `constructor(`, or parameter `name:`) unless preceded by a type-only
/// prefix (`:`, `->`, `as`, `as?`, `is`, `<`, `in`, `out`).
fn names_class_for_type(all: &[&str], at: usize) -> bool {
    let (mut i, mut class) = (at, false);
    while all.get(i) == Some(&"@") {
        i += 1;
        while all.get(i).is_some_and(|w| identifier(w) || w.starts_with('`')) && matches!(all.get(i + 1), Some(&"." | &":")) { i += 2; }
        // The brackets of several annotations come instead of a name.
        if all.get(i) != Some(&"[") { i += 1; }
        if all.get(i) == Some(&"<") { return true; }
        if !matches!(all.get(i), Some(&"(" | &"[")) { continue; }
        let mut depth = 0;
        loop {
            match all.get(i) {
                Some(&"(" | &"[" | &"{") => depth += 1,
                Some(&")" | &"]" | &"}") => depth -= 1,
                Some(&":") => class |= all.get(i + 1) == Some(&":"),
                None => return true,
                _ => (),
            }
            i += 1;
            if depth == 0 { break; }
        }
    }
    if !class { return false; }
    let prev = at.checked_sub(1).map(|p| all[p]);
    let prev2 = at.checked_sub(2).map(|p| all[p]);
    if matches!(prev, Some("<" | "in" | "out" | "as" | "is"))
        || (prev == Some(":") && prev2 != Some(":"))
        || (prev == Some(">") && prev2 == Some("-"))
        || (prev == Some("?") && prev2 == Some("as"))
    {
        return true;
    }
    while matches!(all.get(i), Some(
        &"public" | &"private" | &"protected" | &"internal" | &"open" | &"abstract" | &"final" | &"sealed"
        | &"data" | &"enum" | &"annotation" | &"value" | &"inner" | &"companion" | &"override" | &"lateinit"
        | &"const" | &"inline" | &"operator" | &"infix" | &"tailrec" | &"vararg" | &"suspend" | &"expect"
        | &"actual" | &"external" | &"noinline" | &"crossinline"
    )) {
        i += 1;
    }
    let declaration = match all.get(i) {
        Some(&"package" | &"class" | &"interface" | &"object" | &"fun" | &"val" | &"var") => true,
        Some(&"constructor") => all.get(i + 1) == Some(&"("),
        Some(&w) if (identifier(w) || w.starts_with('`')) && all.get(i + 1) == Some(&":") && all.get(i + 2) != Some(&":") => true,
        _ => false,
    };
    !declaration
}

fn names(frame: &str) -> impl Iterator<Item = (&str, &str)> { frame.lines().skip(1).filter_map(|l| l.split_once(' ')) }

/// The files to compile: those that were changed or added, and all that contain a name whose declaration changed.
fn affected(old: &Rec, new: &Rec) -> Option<BTreeSet<String>> {
    if !old.files.keys().all(|f| new.files.contains_key(f)) { return None; }
    let mut files = BTreeSet::new();
    let mut changed = BTreeSet::new();
    // A type that is not written down can change with anything that the file uses.
    let inferred = |frame: &str| names(frame).filter_map(|(n, _)| n.strip_prefix('?').map(String::from)).collect::<Vec<_>>();
    for (file, digest) in &new.files {
        if old.files.get(file) == Some(digest) { continue; }
        let now = new.frames.get(file)?;
        let package = now.lines().next()?;
        if old.files.contains_key(file) {
            let before = old.frames.get(file)?;
            if before.lines().next()? != package { return None; }
            let count = |frame: &str| {
                let mut all: Vec<_> = names(frame).map(|(n, h)| (n.to_owned(), h.to_owned())).collect();
                all.sort_unstable();
                all
            };
            let (a, b) = (count(before), count(now));
            // Overloads have the same name, so compare the whole sets.
            changed.extend(a.iter().filter(|x| !b.contains(x)).chain(b.iter().filter(|x| !a.contains(x))).map(|x| x.0.trim_start_matches('?').to_owned()));
        } else {
            // The first file of a package can change what a qualified name means.
            if !old.frames.values().any(|f| f.lines().next() == Some(package)) { return None; }
            changed.extend(names(now).map(|(n, _)| n.trim_start_matches('?').to_owned()));
        }
        changed.extend(inferred(now));
        files.insert(file.clone());
    }
    if files.is_empty() { return None; }
    let mut others: BTreeMap<&String, String> = if changed.is_empty() { BTreeMap::new() } else {
        new.files.keys().filter(|f| !files.contains(*f)).map(|f| Some((f, read(f, new)?))).collect::<Option<_>>()?
    };
    loop {
        let next: Vec<&String> = others.iter().filter(|(_, text)| shape::names(text).any(|w| changed.contains(w)))
            .map(|(f, _)| *f).collect();
        if next.is_empty() { break; }
        for file in next {
            changed.extend(inferred(new.frames.get(file)?));
            files.insert(file.clone());
            others.remove(file);
        }
    }
    (files.len() < new.files.len()).then_some(files)
}

pub struct Plan {
    files: BTreeSet<String>,
    added: BTreeSet<String>,
    /// What the compiler said about the other files.
    pub warnings: Vec<String>,
}

impl Plan {
    pub fn why(&self) -> String {
        let names: Vec<_> = self.files.iter().take(3).map(|f| Path::new(f).file_name().unwrap().to_string_lossy()).collect();
        let more = if self.files.len() > 3 { format!(" and {} more", self.files.len() - 3) } else { String::new() };
        format!("KMP declaration edit, compiled only {}{more}", names.join(", "))
    }
}

/// The name of the class that holds the top-level declarations of a file, without its package.
fn facade(file: &str) -> Option<String> {
    let stem = Path::new(file).file_name()?.to_str()?.strip_suffix(".kt")?;
    let first = stem.as_bytes().first()?;
    (first.is_ascii_alphabetic() && stem.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        .then(|| format!("{}{}Kt", first.to_ascii_uppercase() as char, &stem[1..]))
}

/// The classes of a facade in its folder: itself and what its functions contain.
/// `None` if the name of another class differs only in case, which a Mac takes for the same.
fn parts(dir: &Path, facade: &str) -> Option<Vec<PathBuf>> {
    let mut found = vec![];
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if !name.to_ascii_lowercase().strip_prefix(&facade.to_ascii_lowercase()).is_some_and(|rest| rest == ".class" || rest.starts_with('$')) { continue; }
        if !name.starts_with(facade) { return None; }
        found.push(entry.path());
    }
    Some(found)
}

/// Whether a class in a facade, named here by what follows the `$`, comes from the code of a function or property in it.
/// Kotlin also makes classes out of declarations of other files: `annotationImpl$` and `sam$` with the type they
/// implement, and `$wm$` for an enum in an inline function. Such a copy can have positions or values that only the source
/// has, like the defaults of an annotation, or stand for a class that exists.
fn own_class(frame: &str, inner: &str) -> bool {
    let first = inner.split('$').next().unwrap();
    inner == "WhenMappings" || !matches!(first, "annotationImpl" | "sam") && !inner.contains("$wm$") && names(frame).any(|(n, _)| n.trim_start_matches('?') == first)
}

/// Code of these may differ when what it uses comes from a class file and not from a source: an inline function of this
/// module, or a serializer that the compiler plugin looks up.
fn same_from_classes(bytes: &[u8], classes: &Path) -> bool {
    let find = |b: &[u8], what: &[u8]| memchr::memmem::find(b, what);
    if find(bytes, b"kotlinx/serialization/").is_some() { return false; }
    let mut rest = bytes;
    while let Some(at) = find(rest, b"SMAP\n") {
        rest = &rest[at + 5..];
        let map = &rest[..find(rest, b"*E").unwrap_or(rest.len())];
        for line in map.split(|&c| c == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else { return false };
            if classes.join(format!("{line}.class")).exists() { return false; }
        }
    }
    true
}

/// Whether the list of facades that `META-INF/*.kotlin_module` is has this one, and the list with it. The compiler writes a
/// version, flags, and a message with a part per package: its name (1) and the sorted names of its facades (2).
fn with_facade(module: &[u8], package: &str, name: &str) -> Option<(bool, Vec<u8>)> {
    fn varint(b: &[u8], i: &mut usize) -> Option<usize> {
        let (mut n, mut shift) = (0usize, 0);
        loop {
            let c = *b.get(*i)?;
            *i += 1;
            n |= ((c & 0x7f) as usize) << shift;
            if c < 0x80 { return Some(n); }
            shift += 7;
            if shift > 28 { return None; }
        }
    }
    // Every field of a message. All that matter here have a length in front.
    fn fields(b: &[u8]) -> Option<Vec<(usize, &[u8])>> {
        let (mut i, mut all) = (0, vec![]);
        while i < b.len() {
            let tag = varint(b, &mut i)?;
            if tag & 7 != 2 { return None; }
            let len = varint(b, &mut i)?;
            all.push((tag >> 3, b.get(i..i + len)?));
            i += len;
        }
        Some(all)
    }
    fn field(out: &mut Vec<u8>, number: usize, data: &[u8]) {
        out.push((number << 3 | 2) as u8);
        let mut n = data.len();
        while n >= 0x80 { out.push(n as u8 | 0x80); n >>= 7; }
        out.push(n as u8);
        out.extend(data);
    }
    let int = |i: usize| Some(u32::from_be_bytes(module.get(i * 4..i * 4 + 4)?.try_into().unwrap()) as usize);
    let count = int(0)?;
    if count > 8 { return None; }
    let (start, mut out, mut done) = ((count + 2) * 4, vec![], false);
    int(count + 1)?;
    out.extend(&module[..start]);
    for (number, data) in fields(&module[start..])? {
        let inner = if number == 1 { fields(data)? } else { vec![] };
        if inner.first() != Some(&(1, package.as_bytes())) { if number > 15 { return None; } field(&mut out, number, data); continue; }
        // Anything but facades, such as files with one class for several of them, has an order of its own.
        let mut names: Vec<&[u8]> = inner[1..].iter().map(|&(n, d)| (n == 2).then_some(d)).collect::<Option<_>>()?;
        if done || !names.is_sorted() { return None; }
        if names.contains(&name.as_bytes()) { return Some((true, module.into())); }
        names.push(name.as_bytes());
        names.sort_unstable();
        let mut part = vec![];
        field(&mut part, 1, package.as_bytes());
        names.iter().for_each(|n| field(&mut part, 2, n));
        field(&mut out, 1, &part);
        done = true;
    }
    done.then_some((false, out))
}

/// Whether Kotlin's snapshot cannot tell the new classes from the old ones. Plain files have no inline functions, whose
/// bodies it contains. A constant in a field may be private and is still not worth a closer look.
fn same_snapshot(before: &BTreeMap<String, Vec<u8>>, temp: &Path) -> bool {
    let constant = |b: &[u8]| b.windows(13).any(|w| w == b"ConstantValue");
    let after: Vec<_> = crate::files::list_all(temp).into_iter().filter(|f| f.extension().is_some_and(|x| x == "class")).collect();
    after.len() == before.len() && after.iter().all(|file| {
        let (Some(old), Ok(new)) = (before.get(&crate::files::below(file, temp)), fs::read(file)) else { return false };
        *old == new || !constant(old) && !constant(&new)
            && matches!((crate::shape::class(old), crate::shape::class(&new)), (Ok(Some(a)), Ok(Some(b))) if a == b)
    })
}

impl Engine {
    /// Remember that the outputs of this compile are complete, so that the next edit can build on them.
    pub fn plain_kmp_done(&self, at: &Path, r: &mut Rec, warnings: Vec<String>) {
        if let Ok(names) = self.hashes.of(&at.join("names")) {
            r.gives = vec![MARK.into(), names.to_hex().to_string()];
            r.gives.extend(warnings);
        }
    }

    /// Whether an edit can be compiled alone. The record must be about the same settings, libraries and outputs.
    pub fn plain_kmp_plan(&self, step: &str, at: &Path, old: &Rec, new: &Rec) -> Option<Plan> {
        let [mark, names, warnings @ ..] = old.gives.as_slice() else { return None };
        if mark != MARK || old.saw != new.saw || new.files.keys().any(|f| f.contains([',', ':'])) || s(at).contains([',', ':']) { return None; }
        let files = affected(old, new)?;
        // The compiled files have none, or else the result is not used. The others keep theirs.
        let mut kept = vec![];
        for warning in warnings {
            let place = warning.strip_prefix("file://")?;
            let file = old.files.keys().find(|f| place.strip_prefix(f.as_str()).is_some_and(|rest| rest.starts_with(':')))?;
            if !files.contains(file) { kept.push(warning.clone()); }
        }
        // A plain source has neither types nor aliases of its own, but its functions can have parameters of a function type.
        if !new.files.keys().filter(|f| !files.contains(*f)).all(|f| read(f, new).is_some_and(|text| same_as_class(&text))) { return None; }
        if self.hashes.of(&at.join("names")).ok()?.to_hex().as_str() != names { return None; }
        let tree = self.hashes.tree(&at.join("kotlin")).ok()?;
        if hash(tree.iter().flat_map(|(n, h)| [n.as_bytes(), h.as_bytes().as_slice()])) != self.ver(step)?.all { return None; }
        let classes = at.join("kotlin");
        let added = files.iter().filter(|f| !old.files.contains_key(*f)).cloned().collect::<BTreeSet<_>>();
        for file in &files {
            let found = parts(&classes.join(new.frames[file].lines().next()?.replace('.', "/")), &facade(file)?)?;
            if found.is_empty() != added.contains(file) { return None; }
        }
        Some(Plan { files, added, warnings: kept })
    }

    /// Compile the files of the plan against all other classes of the module. After `None` the outputs are incomplete
    /// and only a whole compile can replace them. It also reports any diagnostic in its usual form.
    /// The flag says that Kotlin's snapshot of the old classes is also the one of the new classes.
    pub fn plain_kmp_edit(&self, at: &Path, q: &Msg, r: &Rec, plan: &Plan, libraries: &str) -> Res<Option<(Msg, bool)>> {
        let classes = at.join("kotlin");
        let folder = |file: &str| r.frames[file].lines().next().unwrap().replace('.', "/");
        // The old declarations must not be found next to the new ones.
        let mut before = BTreeMap::new();
        for file in &plan.files {
            for old in facade(file).and_then(|f| parts(&classes.join(folder(file)), &f)).unwrap_or_default() {
                before.insert(crate::files::below(&old, &classes), fs::read(&old).map_err(err(&old))?);
                remove(&old)?;
            }
        }
        let worker = self.worker()?;
        let temp = at.join(format!(".edit-{}", unique()));
        fs::create_dir(&temp).map_err(err(&temp))?;
        let mut single = q.clone();
        single.0.retain(|(k, v)| !matches!(k.as_str(), "source" | "out" | "lib") && !(k == "arg" && v.starts_with("-Xcommon-sources=")));
        let sources: Vec<&str> = q.list("source").filter(|f| plan.files.contains(*f)).collect();
        // Kotlin reads the indexes of the libraries once for as long as they stay the same.
        let session = hash([MARK, libraries].into_iter().chain(q.list("lib")).chain(r.saw.iter().map(|x| x.1.all.as_str())));
        let single = single.all("source", sources.iter().copied()).with("out", s(&temp))
            .with("lib", s(&classes)).all("lib", q.list("lib"))
            .with("arg", format!("-Xcommon-sources={}", sources.join(",")))
            .with("arg", format!("-Xfriend-paths={}", classes.display()))
            .all("names-kept", q.list("source"))
            .with("edit-session", session.as_str());
        let trial = worker.call(single);
        let done = trial.is_ok_and(|a| a.notes.is_empty() && a.msg.get("names-kept") == Some("true"))
            && self.publish_plain(&temp, &classes, r, plan)?;
        let same = done && same_snapshot(&before, &temp);
        remove(&temp)?;
        Ok(done.then(|| (Msg::default().all("compiler", q.list("compiler")).all("plugin", q.list("plugin")).with("edit-session", session), same)))
    }

    fn publish_plain(&self, temp: &Path, classes: &Path, r: &Rec, plan: &Plan) -> Res<bool> {
        let mut expected = BTreeMap::new();
        for file in &plan.files {
            let Some(name) = facade(file) else { return Ok(false) };
            expected.insert(format!("{}/{name}", r.frames[file].lines().next().unwrap().replace('.', "/")), (file, plan.added.contains(file)));
        }
        let (mut out, mut modules, mut seen) = (vec![], vec![], 0);
        for file in crate::files::list_all(temp) {
            let name = crate::files::below(&file, temp);
            if name.starts_with("META-INF/") && name.ends_with(".kotlin_module") { modules.push(name); continue; }
            let Some(class) = name.strip_suffix(".class") else { return Ok(false) };
            if expected.contains_key(class) { seen += 1; }
            else if !class.split_once('$').is_some_and(|(owner, inner)| expected.get(owner).is_some_and(|(file, _)| own_class(&r.frames[*file], inner))) { return Ok(false); }
            let bytes = fs::read(&file).map_err(err(&file))?;
            if !same_from_classes(&bytes, classes) { return Ok(false); }
            out.push((name, bytes));
        }
        let [module] = modules.as_slice() else { return Ok(false) };
        if seen != expected.len() { return Ok(false); }
        let (Ok(partial), Ok(before)) = (fs::read(temp.join(module)), fs::read(classes.join(module))) else { return Ok(false) };
        let mut list = before;
        for (class, (_, added)) in &expected {
            let Some((package, name)) = class.rsplit_once('/') else { return Ok(false) };
            let package = package.replace('/', ".");
            let (Some((true, _)), Some((listed, next))) = (with_facade(&partial, &package, name), with_facade(&list, &package, name)) else { return Ok(false) };
            if listed == *added { return Ok(false); }
            list = next;
        }
        out.push((module.clone(), list));
        for (name, bytes) in out { put(&classes.join(name), &bytes)?; }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(code: &str) -> Option<Vec<String>> {
        frame(&format!("package a.b\nimport c.d\n\n{code}\n")).map(|f| f.lines().map(String::from).collect())
    }

    #[test]
    fn a_snapshot_stays_only_if_no_other_module_can_see_the_edit() {
        // A class with a text, which is either the value of a string or the name of an attribute.
        let class = |name: u8, text: &[u8]| {
            let mut b = b"\xca\xfe\xba\xbe\0\0\0=\0\x06\x01\0\x01".to_vec();
            b.push(name);
            b.extend(b"\x07\0\x01\x01\0\x10java/lang/Object\x07\0\x03\x01\0");
            b.push(text.len() as u8);
            b.extend(text);
            b.extend(b"\0\x21\0\x02\0\x04\0\0\0\0\0\0\0\0");
            b
        };
        let temp = std::env::temp_dir().join(unique());
        let check = |old: &[(&str, Vec<u8>)], new: &[(&str, Vec<u8>)]| {
            remove(&temp).unwrap();
            for (name, bytes) in new { put(&temp.join(name), bytes).unwrap(); }
            same_snapshot(&old.iter().map(|(n, b)| (n.to_string(), b.clone())).collect(), &temp)
        };
        let old = ("a/AKt.class", class(b'A', b"old"));
        let new = ("a/AKt.class", class(b'A', b"new"));
        assert!(check(&[old.clone()], &[new.clone(), ("META-INF/core.kotlin_module", vec![1])]));
        assert!(!check(&[old.clone()], &[("a/AKt.class", class(b'B', b"old"))]));
        assert!(!check(&[old.clone()], &[("a/AKt.class", class(b'A', b"ConstantValue"))]));
        assert!(!check(&[old.clone()], &[new.clone(), ("a/AKt$f.class", class(b'C', b"new"))]));
        assert!(!check(&[old.clone(), ("a/AKt$f.class", class(b'C', b"old"))], &[new]));
        assert!(!check(&[], &[old]));
        remove(&temp).unwrap();
    }

    #[test]
    fn a_frame_has_the_declarations_without_their_bodies() {
        let same = |a: &str, b: &str| assert_eq!(lines(a).unwrap(), lines(b).unwrap(), "{a}\n{b}");
        let differ = |a: &str, b: &str| assert_ne!(lines(a).unwrap(), lines(b).unwrap(), "{a}\n{b}");
        same("fun f(a: Int = 1): Int = a", "/** New. */ fun f(a: Int = 1): Int = a + 1 // more");
        same("fun f() { g() }", "fun f() { val x = h { fun(a: Int) = a }; i(x) }");
        same("fun <T> List<(T) -> Int>.f(a: T): (T) -> Int where T : Any = { 1 }\nval x: Int = 1",
             "fun <T> List<(T) -> Int>.f(a: T): (T) -> Int where T : Any = first()\nval x: Int =\n 2");
        differ("fun f(a: Int = 1): Int = a", "fun f(a: Int = 2): Int = a");
        differ("fun f(): Int = 1", "fun f(): Int? = 1");
        differ("fun f() = 1", "fun f() = 2");
        differ("fun f() = 1", "fun f(): Int = 1");
        differ("val x: Int = 1", "var x: Int = 1");
        // The modifiers belong to the declaration after the body, which is left out.
        differ("fun f(): Int = 1\nprivate fun g() {}", "fun f(): Int = 1\nfun g() {}");
        differ("fun f(): Int = 1\nprivate suspend fun g() {}", "fun f(): Int = 1\nprivate fun g() {}");
        // The import says which type it is.
        let imported = |import: &str, code: &str| frame(&format!("package a\nimport {import}\n{code}\n")).unwrap();
        assert_ne!(imported("b.T", "fun f(): T = x()"), imported("c.T", "fun f(): T = x()"));
        assert_ne!(imported("b.S as T", "fun f(): T = x()"), imported("b.R as T", "fun f(): T = x()"));
        assert_ne!(imported("b.*", "fun f(): T = x()"), imported("c.*", "fun f(): T = x()"));
        assert_eq!(imported("b.x", "fun f(): T = x()"), imported("c.x", "fun f(): T = x()"));
        let names = |code: &str| lines(code).unwrap()[1..].iter().map(|l| l.split(' ').next().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(names("fun f() {}\ninternal fun List<() -> Int>.g(a: (Int) -> Int) = 1\nval x: Int = 1\nvar y = 2\nfun <T : () -> Int> T?.h(): Int = 1\nfun C<in (T) -> Int, out (T) -> Int>.i() {}"),
                   ["f", "?g", "x", "?y", "h", "i"]);
    }

    #[test]
    fn anything_but_plain_declarations_has_no_frame() {
        for code in ["class A", "fun f() {}\nobject B", "fun f(): Any = object : C {}", "fun f() { class D }", "typealias E = Int", "interface F",
            "@G fun f() {}", "fun f() { h@ for (a in b) break@h }", "inline fun f() {}", "operator fun I.plus(a: I): I = a", "fun I.component1(): Int = 1",
            "const val J = 1", "val k by lazy { 1 }", "val Int.l: Int get() = 1", "val m: Int get() = 1", "var n: Int = 1\n private set", "val o: Int",
            "expect fun f()", "actual fun f() {}", "external fun f()", "fun `p q`() {}", "fun f() { contract { } }", "context(r: R) fun f() {}",
            "lateinit var s: S", "fun (() -> Int).f(): Int = 1", "val f: () -> Int =\n fun(): Int = 1", "fun f(): String = \"${object : T {}}\"", "fun f(): Int = 1\n}", "", "println()"] {
            assert_eq!(lines(code), None, "{code}");
        }
        assert_eq!(frame("fun f() {}"), None);
    }

    #[test]
    fn names_in_templates_end_before_most_signs() {
        // The import decides what it is.
        let imported = |from: &str, sign: &str| frame(&format!("package a\nimport {from}.x\nfun f(t: String = \"$x{sign}\"): Int = 1")).unwrap();
        for sign in ["°", "…", "²", "»"] { assert_ne!(imported("b", sign), imported("c", sign), "{sign}"); }
    }

    #[test]
    fn some_sources_differ_from_their_classes() {
        for code in ["typealias A = Int", "fun f(): (a: Int) -> Unit = {}", "class A { val x: List<(Int, b: (Int) -> Int) -> Unit>? = null }",
            "val x: suspend T.(a: Int, Int)\n -> Unit = {}", "fun f(g: (`a b`: Int) /* c */ -> Unit) {}", "fun f(g: (@A(1) a: Int) -> Unit) {}",
            "fun f(): @A(B::class) String = x", "val x: List<@a.A(1, b = [C::class]) String>? = null", "fun f(): @N @A(@D(B::class)) @N String = x",
            "fun f(a: (@A(B::class) Int) -> Int) {}", "fun f(a: Map<Int, @A(B::class) Int>) {}", "val x: @`a b`(B::class) suspend () -> Unit = {}",
            "fun f(): @[N A(B::class)] Int = 1", "fun f(): @A<B>(1) Int = 1",
            "fun f(): @A(B::class) data.Model = x", "fun f(): @A(B::class) internal.Model = x", "fun <data> f(x: data): @A(B::class) data = x",
            "fun f(): @A(B::class) data? = null", "fun @A(B::class) data.ext() {}", "interface I { val x: @A(B::class) data\n fun y(): Int }",
            "interface I { fun f(): () -> @A(B::class) data\n fun y(): Int }", "fun f(a: Map<Int, @A(B::class) data>) {}"] {
            assert!(!same_as_class(code), "{code}");
        }
        for code in ["fun f(a: Int): (Int) -> Unit = {}", "class A(val a: Int) { val x: (Map<Int, Int>, () -> Int) -> Unit = { _, _ -> } }",
            "fun f(a: Any) = when (a) { is Int -> 1; (1) -> 2; else -> g(a) { b: Int -> b } }",
            "@file:OptIn(A::class)\npackage a", "@S(with = B::class) @N data class A(@S(B::class) val a: Int, @S(B::class) b: Int)", "@N @Throws(E::class)\nfun f() {}",
            "@Throws(E::class) suspend fun f() {}", "@OptIn(E::class) public suspend fun f() {}", "class C<T> @S(B::class) constructor(val x: Int)",
            "fun f(): @A(1, \"b\") List<@N Int> = l@{ return@l g(A::class) }", "@[N S(B::class)] class A"] {
            assert!(same_as_class(code), "{code}");
        }
    }

    #[test]
    fn inline_functions_of_this_module_are_found_in_every_package() {
        let classes = std::env::temp_dir().join(unique());
        for name in ["RoKt", "a/InKt"] { put(&classes.join(format!("{name}.class")), b"").unwrap(); }
        let same = |from: &str| same_from_classes(format!("..SMAP\nE.kt\nKotlin\n*S Kotlin\n*F\n+ 1 E.kt\na/EKt\n+ 2 I.kt\n{from}\n*L\n1#1,5:1\n*E\n").as_bytes(), &classes);
        assert!(same("kotlin/collections/CollectionsKt"));
        assert!(!same("a/InKt"));
        assert!(!same("RoKt"));
        remove(&classes).unwrap();
    }

    #[test]
    fn classes_from_other_declarations_are_not_its_own() {
        let frame = frame("package a\nfun f(): Int = 1\nval x = 1\nfun sam() {}").unwrap();
        for inner in ["f$1", "f$1$2", "x$1", "f$$inlined$sortedBy$1", "WhenMappings"] { assert!(own_class(&frame, inner), "{inner}"); }
        for inner in ["annotationImpl$a_A$0", "sam$a_I$0", "f$$inlined$g$1$wm$GKt$WhenMappings", "EntriesMappings", "g$1", "", "WhenMappings$1"] { assert!(!own_class(&frame, inner), "{inner}"); }
    }

    #[test]
    fn every_file_with_a_changed_name_is_affected() {
        let dir = std::env::temp_dir().join(unique());
        let record = |files: &[(&str, &str)], old: Option<&Rec>| {
            let mut r = Rec::default();
            for (name, code) in files {
                let text = format!("package all\n{code}\n");
                let path = dir.join(name);
                put(&path, text.as_bytes()).unwrap();
                r.files.insert(s(&path), blake3::hash(text.as_bytes()).to_hex()[..32].into());
            }
            r.frames = frames(&r, old);
            r.gives = vec![MARK.into(), String::new()];
            r
        };
        let base = [("A.kt", "fun a(): Int = 1"), ("B.kt", "fun b() = a()"), ("C.kt", "fun c(): Int = b()"), ("D.kt", "fun d(): Int = c()"), ("E.kt", "class E")];
        let old = record(&base, None);
        let check = |index: Option<usize>, file: (&'static str, &'static str), expected: Option<&[&str]>| {
            let mut next = base.to_vec();
            match index { Some(i) => next[i] = file, None => next.push(file) }
            let new = record(&next, Some(&old));
            let found = affected(&old, &new).map(|f| f.iter().map(|f| Path::new(f).file_name().unwrap().to_str().unwrap().to_owned()).collect::<Vec<_>>());
            assert_eq!(found.as_deref(), expected.map(|e| e.iter().map(|x| x.to_string()).collect::<Vec<_>>()).as_deref(), "{file:?}");
        };
        check(Some(0), ("A.kt", "fun a(): Int = 2"), Some(&["A.kt"]));
        // The type of b is inferred from a. The one of c is written down.
        check(Some(0), ("A.kt", "fun a(): Long = 2"), Some(&["A.kt", "B.kt", "C.kt"]));
        check(Some(0), ("A.kt", "fun A(): Int = 2"), Some(&["A.kt", "B.kt", "C.kt"]));
        check(Some(3), ("D.kt", "fun d(a: Int): Int = a"), Some(&["D.kt"]));
        check(None, ("F.kt", "fun c(a: String): Int = 1"), Some(&["C.kt", "D.kt", "F.kt"]));
        check(None, ("F.kt", "fun f(): Int = 1"), Some(&["F.kt"]));
        // Used in a file with a class, or not plain itself.
        check(None, ("F.kt", "fun E(): Int = 1"), None);
        check(None, ("F.kt", "class F"), None);
        check(Some(4), ("E.kt", "fun e(): Int = 1"), None);
        check(Some(0), ("A.kt", "class A"), None);
        let mut fewer = old.clone();
        fewer.files.pop_first();
        assert!(affected(&old, &fewer).is_none());
        remove(&dir).unwrap();
    }

    #[test]
    fn a_new_facade_goes_into_the_sorted_list_of_its_package() {
        let module = |names: &[&str]| {
            let mut b = [3u32, 2, 5, 0, 0].iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<_>>();
            for package in ["a", "a.b"] {
                let mut part = vec![10, package.len() as u8];
                part.extend(package.bytes());
                let other: &[&str] = &["OneKt"];
                for name in if package == "a.b" { names } else { other } { part.extend([18, name.len() as u8]); part.extend(name.bytes()); }
                b.push(10);
                if part.len() >= 128 { b.push(part.len() as u8 | 128); b.push((part.len() >> 7) as u8); } else { b.push(part.len() as u8); }
                b.extend(part);
            }
            b
        };
        assert_eq!(with_facade(&module(&["AKt", "CKt"]), "a.b", "BKt").unwrap(), (false, module(&["AKt", "BKt", "CKt"])));
        let long = "N".repeat(120);
        assert_eq!(with_facade(&module(&["AKt"]), "a.b", &long).unwrap(), (false, module(&["AKt", &long])));
        assert_eq!(with_facade(&module(&["AKt"]), "a.b", "AKt").unwrap(), (true, module(&["AKt"])));
        assert!(with_facade(&module(&["CKt", "AKt"]), "a.b", "BKt").is_none());
        assert!(with_facade(&module(&["AKt"]), "a.c", "BKt").is_none());
        let mut multifile = module(&["AKt"]);
        let at = multifile.len() - 5;
        multifile[at] = 34;
        assert!(with_facade(&multifile, "a.b", "BKt").is_none());
        for end in 0..30 { assert!(with_facade(&module(&["AKt"])[..end], "a.b", "BKt").is_none()); }
    }
}
