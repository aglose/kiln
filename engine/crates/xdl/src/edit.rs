//! Changes one build file by operations on its values in effect, as XDL's planner does
//! (`docs/specs/visual-editor-edits.md` of the reference): the text that is not meant stays as it is, byte for byte.
//!
//! All operations of one call are planned on the text, each on the result of the one before, and then either all are
//! written or none. An edit is refused when the last result has an error that was not there before, or when a value changes
//! that it does not name.

use crate::diag::Diag;
use crate::eval::{literal, By, Item, Rec, Scoped, Val};
use crate::format::{format, lay_out};
use crate::project::{Evaluated, Sources};
use crate::schema::{Body, Id, Schema, Ty};
use crate::show::{key, Shown};
use crate::syntax::{parse, parse_value, Block, Document, Entry, Kind, Pos, Prop, Span, Value};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::path::Path;

/// `node` is the path of a value as [`Shown::path`] has it. In the project file, `defaults[Android].minSdk` and
/// `presets["name"].hilt` name what stands in a rule or a preset; a rule also has its number, from 0.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Writes a value, with the blocks around it where they are missing. `{}` switches a feature on.
    Set { node: String, literal: String },
    /// Adds to a list, below what it inherits.
    AddElement { node: String, literal: String },
    /// Takes an element out of a list, or an entry out of a map: `dependencies.implementation[2]`, or the list and
    /// the element as `literal`. An inherited one stays where it is written, and this file says `remove`.
    RemoveElement { node: String, literal: Option<String> },
    /// `node` is `""` for the kind of the module, or a feature.
    ApplyPreset { node: String, preset: String },
}

impl Op {
    /// `[{"op": "set", "node": "java", "literal": "17"}, ...]`, or one operation without the brackets.
    pub fn read(text: &str) -> Result<Vec<Op>, String> {
        let json: Json = serde_json::from_str(text).map_err(|e| format!("the operations are not JSON: {e}"))?;
        let all = match json {
            Json::Array(a) => a,
            one => vec![one],
        };
        all.iter().enumerate().map(|(i, o)| Op::from_json(o).map_err(|m| format!("operation {}: {m}", i + 1))).collect()
    }

    fn from_json(o: &Json) -> Result<Op, String> {
        let get = |k: &str| o.get(k).and_then(Json::as_str).map(String::from);
        let need = |k: &str| get(k).ok_or_else(|| format!("needs \"{k}\" as text"));
        let op = need("op")?;
        let known: &[&str] = match op.as_str() {
            "set" | "addElement" | "removeElement" => &["op", "node", "literal"],
            "applyPreset" => &["op", "node", "preset"],
            _ => return Err(format!("unknown operation '{op}'; there are set, addElement, removeElement and applyPreset")),
        };
        if let Some(k) = o.as_object().and_then(|o| o.keys().find(|k| !known.contains(&k.as_str()))) {
            return Err(format!("{op} takes no \"{k}\""));
        }
        let node = need("node")?;
        Ok(match op.as_str() {
            "set" => Op::Set { node, literal: need("literal")? },
            "addElement" => Op::AddElement { node, literal: need("literal")? },
            "removeElement" => Op::RemoveElement { node, literal: get("literal") },
            _ => Op::ApplyPreset { node, preset: need("preset")? },
        })
    }

    fn label(&self) -> String {
        match self {
            Op::Set { node, literal } => format!("set {node} to {literal}"),
            Op::AddElement { node, literal } => format!("add {literal} to {node}"),
            Op::RemoveElement { node, literal: Some(l) } => format!("remove {l} from {node}"),
            Op::RemoveElement { node, literal: None } => format!("remove {node}"),
            Op::ApplyPreset { node, preset } if node.is_empty() => format!("use preset {preset}"),
            Op::ApplyPreset { node, preset } => format!("use preset {preset} for {node}"),
        }
    }
}

/// What an edit would do. Nothing is written yet.
#[derive(Debug)]
pub struct Plan {
    pub file: String,
    /// SHA-256 of the file before and after, in small hex digits.
    pub before: String,
    pub after: String,
    pub text: String,
    /// As `diff -u` shows it; empty when nothing changes.
    pub diff: String,
    /// The modules whose values in effect change, with those values.
    pub changed: Vec<ModuleChange>,
}

#[derive(Debug, PartialEq)]
pub struct ModuleChange {
    pub module: String,
    pub values: Vec<Change>,
}

#[derive(Debug, PartialEq)]
pub struct Change {
    /// For a list, the list; its elements have no names of their own.
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug)]
pub enum Refusal {
    /// The file is not the one the caller has seen.
    Stale { file: String, expected: String, found: String },
    /// The operation cannot be done: its number from 1, and why.
    Op(usize, String),
    /// The result would have these new errors.
    Errors(usize, Vec<Diag>),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Refusal::Stale { file, expected, found } => write!(f, "{file} has changed: its hash is {found}, not {expected}; read it again"),
            Refusal::Op(n, m) => write!(f, "operation {n}: {m}"),
            Refusal::Errors(n, all) => {
                write!(f, "operation {n} would break the build file:")?;
                all.iter().try_for_each(|e| write!(f, "\n{e}"))
            }
        }
    }
}

impl Plan {
    pub fn json(&self) -> Json {
        let changed = |c: &Change| json!({"path": c.path, "before": c.before, "after": c.after});
        json!({
            "file": self.file, "before": self.before, "after": self.after, "diff": self.diff,
            "changed": self.changed.iter().map(|m| json!({"module": m.module, "values": m.values.iter().map(changed).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        })
    }

    /// Writes the file, if it is still the one that the plan was made for.
    pub fn write(&self, root: &Path) -> Result<(), String> {
        let path = root.join(&self.file);
        let problem = |e: std::io::Error| format!("cannot write {}: {e}", self.file);
        if hash(&std::fs::read(&path).map_err(problem)?) != self.before {
            return Err(format!("{} has changed since the edit was planned; nothing is written", self.file));
        }
        // A reader sees the old file or the new one, never half of it.
        let next = path.with_extension("xdl.new");
        std::fs::write(&next, &self.text).and_then(|()| std::fs::rename(&next, &path)).map_err(problem)
    }
}

pub fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Plans `ops` on one file: a module by path, folder or file, or the project by `tandoor.xdl`.
/// `expected` is the hash of the text that the caller has seen.
pub fn plan(sources: &Sources, file: &str, ops: &[Op], expected: Option<&str>) -> Result<Plan, Refusal> {
    let module = if file == crate::project::FILE || file == ":" {
        None
    } else {
        Some(sources.find(file).ok_or_else(|| Refusal::Op(1, format!("there is no module '{file}'{}", crate::diag::mean(file, sources.modules.iter().map(|m| &m.path)))))?)
    };
    let doc_of = |s: &Sources| -> Document { module.map_or(&s.project, |m| &s.modules[m].doc).clone() };
    let old = doc_of(sources);
    let before = hash(old.text.as_bytes());
    if let Some(e) = expected.filter(|e| !e.eq_ignore_ascii_case(&before)) {
        return Err(Refusal::Stale { file: old.file, expected: e.into(), found: before });
    }
    // A canonical file stays canonical; in any other, only the edited place changes.
    let tidy = [lay_out, format].into_iter().find(|f| f(&old.file, &old.text).is_ok_and(|t| t == old.text));
    let start = shown_all(&Evaluated::new(sources), module);
    let mut now = sources.clone();
    let mut values = start.clone();
    let errors = known(&Evaluated::new(sources));
    let mut open: Vec<(usize, Diag)> = vec![];
    for (i, op) in ops.iter().enumerate() {
        let n = i + 1;
        let doc = doc_of(&now);
        let ev = Evaluated::new(&now);
        let planner = Planner { ev: &ev, doc: &doc, rec: module.map_or(ev.project.as_ref(), |m| ev.modules[m].as_ref().map(|r| &r.0)), project: module.is_none() };
        let (edits, touched) = planner.op(op).map_err(|m| Refusal::Op(n, format!("{}: {m}", op.label())))?;
        let mut text = splice(&doc.text, edits);
        if let Some(tidy) = tidy {
            text = tidy(&doc.file, &text).map_err(|d| Refusal::Errors(n, vec![d]))?;
        }
        let new = parse(&doc.file, text).map_err(|d| Refusal::Errors(n, vec![d]))?;
        match module {
            Some(m) => now.modules[m].doc = new,
            None => now.project = new,
        }
        let ev = Evaluated::new(&now);
        // A later operation may give what this one still lacks; only the last result must be right.
        let mut more = vec![];
        for e in known(&ev) {
            let is = |o: &Diag| o.file == e.file && o.message == e.message;
            if !errors.iter().any(is) {
                more.push((open.iter().find(|o| is(&o.1)).map_or(n, |o| o.0), e));
            }
        }
        open = more;
        let next = shown_all(&ev, module);
        if let Some(touched) = touched {
            for c in changes(&values, &next).iter().flat_map(|m| m.values.iter().map(move |v| (&m.module, v))) {
                if !within(&c.1.path, &touched, module.is_none()) {
                    return Err(Refusal::Op(n, format!("{}: it would also change {} of {}", op.label(), c.1.path, c.0)));
                }
            }
        }
        values = next;
    }
    if let Some(&(n, _)) = open.first() {
        return Err(Refusal::Errors(n, open.into_iter().filter(|o| o.0 == n).map(|o| o.1).collect()));
    }
    let new = doc_of(&now);
    Ok(Plan {
        diff: diff(&old.file, &old.text, &new.text),
        before,
        after: hash(new.text.as_bytes()),
        changed: changes(&start, &values),
        file: old.file,
        text: new.text,
    })
}

type Values = Vec<(String, Vec<Shown>)>;

/// An edit of a module changes that one only; one of the project can change all.
fn shown_all(ev: &Evaluated, module: Option<usize>) -> Values {
    let one = |i: usize| (ev.sources.modules[i].path.clone(), ev.shown(i));
    match module {
        Some(m) => vec![one(m)],
        None => std::iter::once((":".to_string(), ev.shown_project())).chain((0..ev.sources.modules.len()).map(one)).collect(),
    }
}

fn known(ev: &Evaluated) -> Vec<Diag> {
    ev.project().err().unwrap_or_default()
}

/// Per path, with the elements of a list as one value.
fn changes(before: &Values, after: &Values) -> Vec<ModuleChange> {
    fn whole(all: &[Shown]) -> Vec<(&str, Vec<&str>)> {
        let mut out: Vec<(&str, Vec<&str>)> = vec![];
        for v in all {
            let path = list_of(&v.path);
            match out.last_mut() {
                Some(l) if l.0 == path && path != v.path => l.1.push(&v.value),
                _ => out.push((path, vec![&v.value])),
            }
        }
        out
    }
    let text = |v: &[&str], list: bool| if list && v != ["[]"] { format!("[{}]", v.join(", ")) } else { v.join(", ") };
    let mut out = vec![];
    for ((name, a), (_, b)) in before.iter().zip(after) {
        let (a, b) = (whole(a), whole(b));
        let mut values = vec![];
        let list = |p: &str, all: &[Shown]| all.iter().any(|v| v.path.len() > p.len() && list_of(&v.path) == p);
        let (la, lb) = (|p: &str| list(p, &before.iter().find(|m| m.0 == *name).unwrap().1), |p: &str| list(p, &after.iter().find(|m| m.0 == *name).unwrap().1));
        for (p, v) in &a {
            let new = b.iter().find(|x| x.0 == *p);
            if new.is_none_or(|n| n.1 != *v) {
                values.push(Change { path: p.to_string(), before: Some(text(v, la(p))), after: new.map(|n| text(&n.1, lb(p))) });
            }
        }
        for (p, v) in b.iter().filter(|x| !a.iter().any(|y| y.0 == x.0)) {
            values.push(Change { path: p.to_string(), before: None, after: Some(text(v, lb(p))) });
        }
        if !values.is_empty() {
            out.push(ModuleChange { module: name.clone(), values });
        }
    }
    out
}

/// `a.b` of `a.b[3]` and of `a.b[3].library`; a path without a number stays.
fn list_of(path: &str) -> &str {
    let numbered = |i: usize| path[i + 1..].starts_with(|c: char| c.is_ascii_digit());
    path.match_indices('[').find(|&(i, _)| numbered(i)).map_or(path, |(i, _)| &path[..i])
}

/// Is a changed value part of what the operation named? A rule's values show up in modules, maybe inside a feature.
fn within(path: &str, touched: &str, project: bool) -> bool {
    let part = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.is_empty() || r.starts_with(['.', '[']));
    part(path, touched) || part(touched, path) || project && path.match_indices('.').any(|(i, _)| part(&path[i + 1..], touched))
}

// The places in a file.

#[derive(Clone, Debug)]
pub(crate) enum Seg {
    Name(String),
    Index(usize),
    Key(Value),
}

pub(crate) fn segments(node: &str) -> Result<Vec<Seg>, String> {
    let bad = || format!("'{node}' is not a path such as dependencies.implementation[0]");
    let mut out = vec![];
    let mut rest = node;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('[') {
            // A key in quotes can contain ']'.
            let mut quoted = false;
            let end = r.find(|c: char| {
                quoted ^= c == '"';
                c == ']' && !quoted
            });
            let end = end.ok_or_else(bad)?;
            out.push(match r[..end].trim() {
                n if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => Seg::Index(n.parse().map_err(|_| bad())?),
                k if crate::syntax::is_name(k) => Seg::Key(Value { kind: Kind::Ident(k.into()), span: Span { start: 0, end: 0 }, doc: None }),
                k => Seg::Key(parse_value(k)?),
            });
            rest = &r[end + 1..];
            rest = rest.strip_prefix('.').unwrap_or(rest);
        } else {
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            if !crate::syntax::is_name(&rest[..end]) {
                return Err(bad());
            }
            out.push(Seg::Name(rest[..end].into()));
            rest = &rest[end..];
            rest = rest.strip_prefix('.').unwrap_or(rest);
        }
    }
    Ok(out)
}

fn path_text(segs: &[Seg]) -> String {
    let mut out = String::new();
    for s in segs {
        match s {
            Seg::Name(n) if out.is_empty() => out.push_str(n),
            Seg::Name(n) => out.push_str(&format!(".{n}")),
            Seg::Index(i) => out.push_str(&format!("[{i}]")),
            Seg::Key(k) => out.push_str(&format!("[{}]", key(k))),
        }
    }
    out
}

/// Keys are the same whether they stand in quotes or not.
fn same_key(a: &Value, b: &Value) -> bool {
    key(a) == key(b)
}

/// How far the file itself writes the path.
enum Found<'d> {
    Written(&'d Value),
    /// The block has no property for segment `at`.
    Block(&'d Block, usize),
    /// The map, plain or as operations, has no entry for segment `at`.
    Map(&'d Value, usize),
    /// Element `at` of a list comes from elsewhere.
    Inherited(usize),
}

struct Planner<'e, 'a> {
    ev: &'e Evaluated<'a>,
    doc: &'e Document,
    rec: Option<&'e Rec<'a>>,
    project: bool,
}

type Edits = Vec<(Span, String)>;
type Planned = Result<(Edits, Option<String>), String>;

/// The start of a walk: a block, what it can hold, the path below it, and whether it is a rule.
struct Start<'d> {
    block: &'d Block,
    scope: Scoped<'static>,
    segs: Vec<Seg>,
    rule: bool,
}

impl<'e> Planner<'e, '_> {
    fn s(&self) -> &'static Schema {
        self.ev.s
    }

    fn op(&self, op: &Op) -> Planned {
        match op {
            Op::Set { node, literal } => self.set(node, one_value(literal)?),
            Op::AddElement { node, literal } => self.add(node, one_value(literal)?),
            Op::RemoveElement { node, literal } => self.remove(node, literal.as_deref()),
            Op::ApplyPreset { node, preset } => self.preset(node, preset),
        }
    }

    fn start(&self, node: &str) -> Result<Start<'e>, String> {
        let mut segs = segments(node)?;
        let block = self.doc.blocks.first().ok_or("the file is empty")?;
        let table = match segs.first() {
            Some(Seg::Name(n)) if self.project && (n == "defaults" || n == "presets") && segs.len() > 1 => n.clone(),
            _ => {
                let root = match self.rec {
                    Some(r) => r.scope,
                    None => return Err("the kind of the module is unclear; correct its first line by hand".into()),
                };
                return Ok(Start { block, scope: Scoped::of(self.s(), root), segs, rule: false });
            }
        };
        let missing = |what: String| format!("there is no {what} in {}", self.doc.file);
        let rules: Vec<(&Block, String)> = match block.get(&table).map(|p| &p.value.kind) {
            Some(Kind::List(l)) => l.iter().filter_map(|v| if let Kind::Block(b) = &v.kind { Some((b, b.head_text())) } else { None }).collect(),
            Some(Kind::Map(m)) => m.iter().filter_map(|e| if let Kind::Block(b) = &e.value.kind { Some((b, key(&e.key))) } else { None }).collect(),
            _ => vec![],
        };
        let found = match &segs[1] {
            Seg::Index(i) => rules.get(*i),
            Seg::Key(k) if table == "presets" => rules.iter().find(|r| r.1 == key(k)),
            Seg::Key(k) => {
                let name = key(k);
                let name = name.trim_matches('"');
                let mut hits = rules.iter().filter(|r| r.1 == name);
                let first = hits.next();
                if hits.next().is_some() {
                    return Err(format!("several defaults are for {name}; name one by its number, from 0"));
                }
                first
            }
            Seg::Name(_) => return Err(format!("name the rule: {table}[...]")),
        };
        let (rule, _) = found.ok_or_else(|| missing(path_text(&segs[..2])))?;
        let scope = self.ev.rules.scoped(self.s(), rule).ok_or("the head of this rule is not clear")?;
        segs.drain(..2);
        if segs.is_empty() {
            return Err("name a value in this rule".into());
        }
        Ok(Start { block: rule, scope, segs, rule: true })
    }

    /// The value in effect at a path of a file that is evaluated.
    fn in_effect(&self, segs: &[Seg]) -> Option<&'e Item<'_>> {
        let mut rec = self.rec?;
        let mut item: Option<&Item> = None;
        for seg in segs {
            match (seg, item.map(|i| &i.val)) {
                (Seg::Name(n), None | Some(Val::Rec(_))) => {
                    if let Some(Val::Rec(r)) = item.map(|i| &i.val) {
                        rec = r;
                    }
                    match rec.get(self.s(), n) {
                        Some(i) => item = Some(i),
                        None => {
                            rec = rec.ext(self.s(), n)?;
                            item = None;
                        }
                    }
                }
                (Seg::Index(i), Some(Val::List { items, .. })) => item = Some(items.get(*i)?),
                (Seg::Key(k), Some(Val::Map { entries, .. })) => item = Some(&entries.iter().find(|e| same_key(e.0, k))?.1),
                _ => return None,
            }
        }
        item
    }

    fn find(&self, st: &Start<'e>) -> Result<Found<'e>, String> {
        let mut block = Some(st.block);
        let mut scope = Some(st.scope.clone());
        let mut value: Option<&'e Value> = None;
        let mut ty: Option<&'static Ty> = None;
        for (i, seg) in st.segs.iter().enumerate() {
            match seg {
                Seg::Name(n) => {
                    let b = block.ok_or_else(|| format!("{} has no parts", path_text(&st.segs[..i])))?;
                    let x = scope.as_ref().ok_or_else(|| format!("{} has no parts", path_text(&st.segs[..i])))?;
                    let written = self.property(b, x, n);
                    ty = x.props.iter().find(|p| &*p.name == n).map(|p| &p.ty);
                    scope = match ty {
                        Some(ty) => record(self.s(), ty, st.segs.get(i + 1)),
                        None => x.exts.iter().find(|e| &*self.s().scopes[**e].block == n).map(|e| Scoped::of(self.s(), *e)),
                    };
                    let Some(p) = written else { return Ok(Found::Block(b, i)) };
                    value = Some(&p.value);
                }
                Seg::Index(n) => {
                    let list = value.ok_or("a path starts with a name")?;
                    let elements = elements(list);
                    let element = if st.rule {
                        *elements.get(*n).ok_or_else(|| format!("{} is not written here", path_text(&st.segs[..=i])))?
                    } else {
                        let item = self.in_effect(&st.segs[..=i]).ok_or_else(|| format!("there is no {}", path_text(&st.segs[..=i])))?;
                        match elements.iter().find(|e| item.at.by == By::File && e.span.start == item_start(item)) {
                            Some(e) => e,
                            None => return Ok(Found::Inherited(i)),
                        }
                    };
                    ty = ty.and_then(|t| element_type(self.s(), t));
                    scope = ty.and_then(|t| record(self.s(), t, st.segs.get(i + 1)));
                    value = Some(element);
                }
                Seg::Key(k) => {
                    let map = value.ok_or("a path starts with a name")?;
                    ty = ty.and_then(|t| element_type(self.s(), t));
                    scope = ty.and_then(|t| record(self.s(), t, st.segs.get(i + 1)));
                    match entries(map).into_iter().find(|e| same_key(&e.key, k)) {
                        Some(e) => value = Some(&e.value),
                        None => return Ok(Found::Map(map, i)),
                    }
                }
            }
            block = value.and_then(|v| if let Kind::Block(b) = &v.kind { Some(b) } else { None });
        }
        value.map(Found::Written).ok_or_else(|| "name a value".into())
    }

    /// A property by its name, or a feature by a preset for it.
    fn property(&self, b: &'e Block, scope: &Scoped, name: &str) -> Option<&'e Prop> {
        b.get(name).or_else(|| {
            let s = self.s();
            let ext = scope.exts.iter().filter(|e| &*s.scopes[**e].block == name).collect::<Vec<_>>();
            let rules = &self.ev.rules;
            b.props.iter().find(|p| rules.preset(&p.name.text).and_then(|i| rules.presets[i].target).is_some_and(|t| ext.contains(&&t)))
        })
    }

    /// Does something else than this file give the value elements or entries?
    fn inherits(&self, st: &Start, segs: &[Seg]) -> bool {
        st.rule || match self.in_effect(segs).map(|i| &i.val) {
            Some(Val::List { items, .. }) => items.iter().any(|i| i.at.by != By::File),
            Some(Val::Map { entries, .. }) => entries.iter().any(|e| e.1.at.by != By::File),
            _ => false,
        }
    }

    fn set(&self, node: &str, text: String) -> Planned {
        let st = self.start(node)?;
        let (edit, upto) = match self.find(&st)? {
            Found::Written(v) => (vec![(v.span, text)], st.segs.len()),
            Found::Inherited(i) => return Err(format!("{} is not written in this file; remove it and add another one", path_text(&st.segs[..=i]))),
            Found::Block(b, i) => {
                let value = self.around(&st, i + 1, text)?;
                let Seg::Name(n) = &st.segs[i] else { unreachable!() };
                (self.insert(&st, b, i, n, &value), i + 1)
            }
            Found::Map(m, i) => {
                let Seg::Key(k) = &st.segs[i] else { unreachable!() };
                let entry = format!("{}: {}", literal(k), self.around(&st, i + 1, text)?);
                (self.into_map(m, &entry), i + 1)
            }
        };
        Ok((edit, Some(path_text(&st.segs[..upto]))))
    }

    /// `text` with the blocks and maps around it that the path names from segment `i` on.
    fn around(&self, st: &Start, i: usize, text: String) -> Result<String, String> {
        let Some(seg) = st.segs.get(i) else { return Ok(text) };
        let inner = self.around(st, i + 1, text)?;
        Ok(match seg {
            Seg::Name(n) => format!("{{ {n} {inner} }}"),
            Seg::Key(k) if self.inherits(st, &st.segs[..i]) => format!("{{ put [{}: {inner}] }}", literal(k)),
            Seg::Key(k) => format!("[{}: {inner}]", literal(k)),
            Seg::Index(_) => return Err(format!("{} is not written in this file", path_text(&st.segs[..=i]))),
        })
    }

    fn into_map(&self, map: &Value, entry: &str) -> Edits {
        let spans = |m: &[Entry]| m.iter().map(|e| Span { start: e.key.span.start, end: e.value.span.end }).collect::<Vec<_>>();
        match &map.kind {
            Kind::Map(m) => append(&self.doc.text, map.span, &spans(m), entry),
            Kind::Block(b) => match b.get("put").or_else(|| b.get("reset")).or_else(|| b.get("seed")) {
                Some(p) => self.into_map(&p.value, entry),
                None => self.into_block(b, &format!("put [{entry}]")),
            },
            _ => vec![],
        }
    }

    /// Adds an operation at the end of `{ append [...] }`.
    fn into_block(&self, b: &Block, prop: &str) -> Edits {
        let spans: Vec<_> = b.props.iter().map(prop_span).collect();
        append(&self.doc.text, Span { start: b.open, end: b.span.end }, &spans, prop)
    }

    /// Puts a property where the schema has it: after the nearest one before it, or before the nearest one after it.
    fn insert(&self, st: &Start, b: &Block, i: usize, name: &str, value: &str) -> Edits {
        let text = &self.doc.text;
        let scope = self.scope_at(st, i);
        let rank = |n: &str| {
            let (s, x) = (self.s(), scope.as_ref()?);
            rank(s, x, n).or_else(|| rank(s, x, &s.scopes[self.ev.rules.presets[self.ev.rules.preset(n)?].target?].block))
        };
        let new = format!("{name} {value}");
        let mine = rank(name);
        let before = b.props.iter().filter(|p| rank(&p.name.text).is_some_and(|r| Some(r) < mine)).max_by_key(|p| rank(&p.name.text));
        if let Some(p) = before {
            return after(text, prop_span(p), &new);
        }
        if let Some(p) = b.props.iter().filter(|p| rank(&p.name.text).is_some_and(|r| Some(r) > mine)).min_by_key(|p| rank(&p.name.text)) {
            let start = p.doc.map_or(p.name.span.start, |d| d.start);
            let at = Span { start, end: start };
            let separator = if first_on_line(text, start) { format!("\n{}", indent(text, start)) } else { ", ".into() };
            return vec![(at, new + &separator)];
        }
        self.into_block(b, &new)
    }

    /// What the block that segment `i` stands in can hold.
    fn scope_at(&self, st: &Start, i: usize) -> Option<Scoped<'static>> {
        let mut scope = Some(st.scope.clone());
        let mut ty: Option<&'static Ty> = None;
        for (n, seg) in st.segs[..i].iter().enumerate() {
            if let Seg::Name(name) = seg {
                let x = scope?;
                ty = x.props.iter().find(|p| *p.name == **name).map(|p| &p.ty);
                scope = match ty {
                    Some(t) => record(self.s(), t, st.segs.get(n + 1)),
                    None => x.exts.iter().find(|e| *self.s().scopes[**e].block == **name).map(|e| Scoped::of(self.s(), *e)),
                };
            } else {
                ty = ty.and_then(|t| element_type(self.s(), t));
                scope = ty.and_then(|t| record(self.s(), t, st.segs.get(n + 1)));
            }
        }
        scope
    }

    fn add(&self, node: &str, text: String) -> Planned {
        let st = self.start(node)?;
        let value = parse_value(&text)?;
        let items: &[Item] = match self.in_effect(&st.segs).filter(|_| !st.rule).map(|i| &i.val) {
            Some(Val::List { items, .. }) => items,
            Some(Val::Rules) | None => &[],
            Some(_) => return Err(format!("{node} is not a list")),
        };
        // A new rule can reach anything.
        let whole = Some(path_text(&st.segs)).filter(|p| !self.project || st.rule || !matches!(p.as_str(), "defaults" | "presets"));
        if let Some((i, _)) = items.iter().enumerate().find(|(_, i)| matches!(i.val, Val::One(v) if v.same(&value))) {
            return Err(format!("it is already there, as {node}[{i}]"));
        }
        let edits = match self.find(&st)? {
            Found::Written(v) => match &v.kind {
                Kind::List(l) => {
                    if elements(v).iter().any(|e| e.same(&value)) {
                        return Err("it is already there".into());
                    }
                    // What a default appends comes after a plain list; the new element goes to the very end.
                    if items.last().is_some_and(|i| i.at.by != By::File) && !l.is_empty() {
                        vec![(v.span, format!("{{ seed {}, append [{text}] }}", v.span.text(&self.doc.text)))]
                    } else {
                        self.into_list(v, &text)
                    }
                }
                Kind::Block(b) => match b.get("append") {
                    Some(p) => self.into_list(&p.value, &text),
                    None => match b.get("seed").or_else(|| b.get("reset")).filter(|_| !self.inherits(&st, &st.segs)) {
                        Some(p) => self.into_list(&p.value, &text),
                        None => self.into_block(b, &format!("append [{text}]")),
                    },
                },
                _ => return Err(format!("{node} is not a list")),
            },
            found => {
                let list = if self.inherits(&st, &st.segs) { format!("{{ append [{text}] }}") } else { format!("[{text}]") };
                let _ = found;
                self.set(node, list)?.0
            }
        };
        Ok((edits, whole))
    }

    fn into_list(&self, list: &Value, text: &str) -> Edits {
        let Kind::List(l) = &list.kind else { return vec![] };
        append(&self.doc.text, list.span, &l.iter().map(|v| v.span).collect::<Vec<_>>(), text)
    }

    fn remove(&self, node: &str, element: Option<&str>) -> Planned {
        let mut st = self.start(node)?;
        if let Some(text) = element {
            let value = parse_value(&one_value(text)?)?;
            let nth = if st.rule {
                match self.find(&st)? {
                    Found::Written(v) => elements(v).iter().position(|e| e.same(&value)),
                    _ => None,
                }
            } else {
                match self.in_effect(&st.segs).map(|i| &i.val) {
                    Some(Val::List { items, .. }) => items.iter().position(|i| matches!(i.val, Val::One(v) if v.same(&value))),
                    _ => None,
                }
            };
            st.segs.push(Seg::Index(nth.ok_or_else(|| format!("{node} has no {text}"))?));
        }
        let (last, list) = match st.segs.split_last() {
            Some((l @ (Seg::Index(_) | Seg::Key(_)), rest)) => (l.clone(), rest.to_vec()),
            _ => return Err("name an element, such as dependencies.implementation[0]".into()),
        };
        let whole = Some(path_text(&list));
        let up = Start { segs: list.clone(), scope: st.scope.clone(), ..st };
        match self.find(&st)? {
            Found::Written(v) => {
                let Found::Written(container) = self.find(&up)? else { return Err(format!("{node} is not written here")) };
                // An entry that a default also has would come back.
                if let (Seg::Key(k), false) = (&last, st.rule) {
                    let below = |i: &Item| i.at.by != By::File || matches!(&i.val, Val::Rec(r) if r.props.iter().any(|p| p.1.at.by != By::File && p.1.at.by != By::Schema));
                    if self.in_effect(&st.segs).is_some_and(below) {
                        return Err(format!("this file and a default both write {}; remove the default, or write `remove [{}]` by hand", path_text(&st.segs), literal(k)));
                    }
                }
                Ok((self.delete(container, v, &up)?, whole))
            }
            Found::Inherited(_) | Found::Block(..) | Found::Map(..) => {
                let item = self.in_effect(&st.segs).ok_or_else(|| format!("there is no {}", path_text(&st.segs)))?;
                let gone = match &last {
                    Seg::Key(k) => literal(k),
                    _ => {
                        let (doc, at) = (if item.at.by == By::File { self.doc } else { &self.ev.sources.project }, item.at);
                        if at.by == By::Schema {
                            return Err("the schema says it, and `remove` cannot take that away; set the whole list".into());
                        }
                        let v = value_at(doc, at.pos).ok_or("its place is not found")?;
                        let twins = match self.in_effect(&list).map(|i| &i.val) {
                            Some(Val::List { items, .. }) => items.iter().filter(|i| matches!((&i.val, &item.val), (Val::One(a), Val::One(b)) if a.same(b))).count(),
                            _ => 1,
                        };
                        if twins > 1 {
                            return Err("it is there more than once, and `remove` would take away all".into());
                        }
                        literal(v)
                    }
                };
                let edits = match self.find(&up)? {
                    Found::Written(v) => match &v.kind {
                        Kind::Block(b) => match b.get("remove") {
                            Some(p) => self.into_list(&p.value, &gone),
                            None => self.into_block(b, &format!("remove [{gone}]")),
                        },
                        _ => vec![(v.span, format!("{{ seed {}, remove [{gone}] }}", v.span.text(&self.doc.text)))],
                    },
                    _ => self.set(&path_text(&list), format!("{{ remove [{gone}] }}"))?.0,
                };
                Ok((edits, whole))
            }
        }
    }

    /// Deletes an element that this file writes. What is empty then goes too, but for a plain `[]`.
    fn delete(&self, container: &Value, v: &Value, up: &Start<'e>) -> Result<Edits, String> {
        let text = &self.doc.text;
        let in_plain = |c: &Value| -> Option<(Vec<Span>, usize)> {
            match &c.kind {
                Kind::List(l) => Some((l.iter().map(|x| Span { start: x.doc.map_or(x.span.start, |d| d.start), end: x.span.end }).collect(), l.iter().position(|x| x.span == v.span)?)),
                Kind::Map(m) => Some((m.iter().map(|e| Span { start: e.doc.map_or(e.key.span.start, |d| d.start), end: e.value.span.end }).collect(), m.iter().position(|e| e.value.span == v.span)?)),
                _ => None,
            }
        };
        if let Some((spans, i)) = in_plain(container) {
            return Ok(vec![cut(text, &spans, i)]);
        }
        let Kind::Block(ops) = &container.kind else { return Err("it is not in a list".into()) };
        for (n, op) in ops.props.iter().enumerate() {
            let Some((spans, i)) = in_plain(&op.value) else { continue };
            if spans.len() > 1 || matches!(&*op.name.text, "seed" | "reset") {
                return Ok(vec![cut(text, &spans, i)]);
            }
            let spans: Vec<_> = ops.props.iter().map(prop_span).collect();
            if spans.len() > 1 {
                return Ok(vec![cut(text, &spans, n)]);
            }
            // `implementation { append [x] }` without x says nothing.
            let (Seg::Name(name), parent) = up.segs.split_last().ok_or("name a list")? else { return Ok(vec![cut(text, &spans, n)]) };
            let block = if parent.is_empty() {
                up.block
            } else {
                match self.find(&Start { segs: parent.to_vec(), scope: up.scope.clone(), ..*up })? {
                    Found::Written(Value { kind: Kind::Block(b), .. }) => b,
                    _ => return Err("the block around it is not found".into()),
                }
            };
            let at = block.props.iter().position(|p| *p.name.text == **name).ok_or("the list is not found")?;
            return Ok(vec![cut(text, &block.props.iter().map(prop_span).collect::<Vec<_>>(), at)]);
        }
        Err("it is not in a list".into())
    }

    fn preset(&self, node: &str, name: &str) -> Planned {
        let rules = &self.ev.rules;
        let i = rules.preset(name).ok_or_else(|| format!("there is no preset '{name}'{}", crate::diag::mean(name, rules.presets.iter().map(|p| p.name))))?;
        let target = rules.presets[i].target.ok_or("this preset has an error")?;
        let st = self.start(node)?;
        if st.rule || self.project {
            return Err("a preset is used by a module; to build a preset on another one, write its name by hand".into());
        }
        let s = self.s();
        let says = |id: Id| format!("the preset is for {}", s.scopes[id].block);
        if st.segs.is_empty() {
            if st.scope.id != Some(target) {
                return Err(says(target));
            }
            let head = st.block.head.first().ok_or("the module has no kind")?;
            return Ok((vec![(head.span, name.into())], None));
        }
        let (Some(Seg::Name(n)), 1) = (st.segs.first(), st.segs.len()) else { return Err("name a feature, or \"\" for the module".into()) };
        if *s.scopes[target].block != **n {
            return Err(says(target));
        }
        let edits = match self.property(st.block, &st.scope, n) {
            Some(p) => vec![(p.name.span, name.into())],
            None => self.insert(&st, st.block, 0, name, "{}"),
        };
        Ok((edits, Some(n.clone())))
    }
}

fn one_value(text: &str) -> Result<String, String> {
    parse_value(text).map(|_| text.trim().to_string())
}

fn item_start(i: &Item) -> Pos {
    match &i.val {
        Val::One(v) => v.span.start,
        Val::Rec(r) => r.at.pos,
        _ => i.at.pos,
    }
}

/// The value that starts at a place.
fn value_at(doc: &Document, pos: Pos) -> Option<&Value> {
    fn block(b: &Block, pos: Pos) -> Option<&Value> {
        b.props.iter().find(|p| p.value.span.start <= pos && pos < p.value.span.end).and_then(|p| value(&p.value, pos))
    }
    fn value(v: &Value, pos: Pos) -> Option<&Value> {
        if v.span.start == pos && !matches!(v.kind, Kind::List(_) | Kind::Map(_)) {
            return Some(v);
        }
        match &v.kind {
            Kind::List(l) => l.iter().find(|x| x.span.start <= pos && pos < x.span.end).and_then(|x| value(x, pos)),
            Kind::Map(m) => m.iter().find(|x| x.value.span.start <= pos && pos < x.value.span.end).and_then(|x| value(&x.value, pos)),
            Kind::Block(b) => block(b, pos),
            _ => None,
        }
    }
    doc.blocks.iter().find_map(|b| block(b, pos))
}

/// The elements that a list writes, plain or in operations, in the order they take effect.
fn elements(v: &Value) -> Vec<&Value> {
    match &v.kind {
        Kind::List(l) => l.iter().collect(),
        Kind::Block(b) => ["prepend", "seed", "reset", "append"].iter().filter_map(|o| b.get(o)).flat_map(|p| elements(&p.value)).collect(),
        _ => vec![],
    }
}

fn entries(v: &Value) -> Vec<&Entry> {
    match &v.kind {
        Kind::Map(m) => m.iter().collect(),
        Kind::Block(b) => ["put", "seed", "reset"].iter().filter_map(|o| b.get(o)).flat_map(|p| entries(&p.value)).collect(),
        _ => vec![],
    }
}

/// Where a property or a feature stands in a block: as in the schema, but features before what the module uses and how
/// it is tested.
pub(crate) fn rank(s: &Schema, scope: &Scoped, name: &str) -> Option<usize> {
    const LAST: [&str; 4] = ["dependencies", "testDependencies", "testing", "lint"];
    let ext = |n: &str| scope.exts.iter().position(|e| &*s.scopes[*e].block == n);
    let i = scope.props.iter().position(|p| &*p.name == name).or_else(|| Some(1000 + ext(name)?))?;
    Some(LAST.iter().position(|l| *l == name).map_or(i, |l| 2000 + l))
}

pub(crate) fn element_type(s: &'static Schema, ty: &'static Ty) -> Option<&'static Ty> {
    match ty {
        Ty::List(e) | Ty::Map(_, e) => Some(e),
        Ty::Alias(a) => match &s.aliases[*a].body {
            Body::Union(all) => all.iter().find_map(|b| element_type(s, &b.0)),
            _ => None,
        },
        _ => None,
    }
}

/// The record that a type is, or of several the first that has the property named next.
pub(crate) fn record(s: &'static Schema, ty: &'static Ty, next: Option<&Seg>) -> Option<Scoped<'static>> {
    match ty {
        Ty::Scope(id) => Some(Scoped::of(s, *id)),
        Ty::Alias(a) => match &s.aliases[*a].body {
            Body::Union(all) => all.iter().filter_map(|b| record(s, &b.0, next)).find(|r| match next {
                Some(Seg::Name(n)) => r.props.iter().any(|p| *p.name == **n),
                _ => true,
            }),
            _ => None,
        },
        _ => None,
    }
}

// Changing text.

fn prop_span(p: &Prop) -> Span {
    Span { start: p.doc.map_or(p.name.span.start, |d| d.start), end: p.value.span.end }
}

fn line_start(text: &str, at: Pos) -> usize {
    text[..at as usize].rfind('\n').map_or(0, |i| i + 1)
}

fn first_on_line(text: &str, at: Pos) -> bool {
    text[line_start(text, at)..at as usize].trim().is_empty()
}

/// The spaces that the line of `at` starts with.
fn indent(text: &str, at: Pos) -> &str {
    let line = &text[line_start(text, at)..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// After an item: a comma, spaces and a `//` comment. Where they end, and whether the line ends there.
fn trail(text: &str, end: Pos) -> (usize, bool) {
    let rest = &text[end as usize..];
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    let tail = line.trim_start().strip_prefix(',').unwrap_or(line).trim_start();
    if tail.trim().is_empty() || tail.starts_with("//") {
        (end as usize + line.trim_end().len(), true)
    } else {
        (end as usize, false)
    }
}

/// A new item after another one: on a line of its own if that has one.
fn after(text: &str, item: Span, new: &str) -> Edits {
    let (end, alone) = trail(text, item.end);
    if alone && first_on_line(text, item.start) {
        let at = end as Pos;
        return vec![(Span { start: at, end: at }, format!("\n{}{new}", indent(text, item.start)))];
    }
    vec![(Span { start: item.end, end: item.end }, format!(", {new}"))]
}

/// A new item at the end of `[...]` or `{...}`.
fn append(text: &str, container: Span, items: &[Span], new: &str) -> Edits {
    let block = text.as_bytes()[container.start as usize] == b'{';
    if let Some(last) = items.last() {
        let mut edits = after(text, *last, new);
        // Items on lines of their own need no comma, but a list that has them gets one.
        if edits[0].1.starts_with('\n') && !block {
            let rest = &text[last.end as usize..];
            if rest.trim_start_matches([' ', '\t']).starts_with(',') {
                edits[0].1.push(',');
            } else {
                edits.insert(0, (Span { start: last.end, end: last.end }, ",".into()));
            }
        }
        return edits;
    }
    let inside = &text[container.start as usize + 1..container.end as usize - 1];
    let close = container.end - 1;
    let pad = indent(text, container.start);
    if !inside.trim().is_empty() && inside.contains('\n') || block && !inside.contains('\n') && first_word_on_line(text, container.start) {
        // Only comments, or `{}` at the end of its line: a line for the new item, before the closing bracket.
        let at = container.start as usize + 1 + inside.trim_end().len();
        return vec![(Span { start: at as Pos, end: close }, format!("\n{pad}  {new}\n{pad}"))];
    }
    let new = if block { format!(" {new} ") } else { new.to_string() };
    vec![(Span { start: container.start + 1, end: close }, new)]
}

/// Is `name {` the only thing on its line before the brace?
fn first_word_on_line(text: &str, brace: Pos) -> bool {
    let before = text[line_start(text, brace)..brace as usize].trim();
    !before.contains(['{', '[', ','])
}

/// Takes item `i` out: with its line when it has one of its own, else with one comma.
fn cut(text: &str, items: &[Span], i: usize) -> (Span, String) {
    let item = items[i];
    let (end, alone) = trail(text, item.end);
    if alone && first_on_line(text, item.start) {
        let end = if text[end..].trim_start_matches([' ', '\t', '\r']).starts_with('\n') { end + text[end..].find('\n').unwrap() + 1 } else { end };
        return (Span { start: line_start(text, item.start) as Pos, end: end as Pos }, String::new());
    }
    let span = match (items.get(i + 1), i.checked_sub(1).map(|p| items[p])) {
        (Some(next), _) if !text[item.end as usize..next.start as usize].contains('\n') => Span { start: item.start, end: next.start },
        (_, Some(before)) => Span { start: before.end, end: item.end },
        _ => item,
    };
    (span, String::new())
}

fn splice(text: &str, mut edits: Edits) -> String {
    edits.sort_by_key(|e| e.0.start);
    let mut out = String::with_capacity(text.len() + 100);
    let mut at = 0;
    for (span, new) in edits {
        out.push_str(&text[at..span.start as usize]);
        out.push_str(&new);
        at = span.end as usize;
    }
    out + &text[at..]
}

/// The change as `diff -u` writes it, with three lines around each place.
pub fn diff(file: &str, old: &str, new: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (ma, mb) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    if ma.is_empty() && mb.is_empty() {
        return String::new();
    }
    // The longest common lines of what is between the first and the last difference.
    let mut best = vec![vec![0u32; mb.len() + 1]; ma.len() + 1];
    for i in (0..ma.len()).rev() {
        for j in (0..mb.len()).rev() {
            best[i][j] = if ma[i] == mb[j] { best[i + 1][j + 1] + 1 } else { best[i + 1][j].max(best[i][j + 1]) };
        }
    }
    let mut lines: Vec<(char, &str)> = a[..start].iter().map(|l| (' ', *l)).collect();
    let (mut i, mut j) = (0, 0);
    while i < ma.len() || j < mb.len() {
        if i < ma.len() && j < mb.len() && ma[i] == mb[j] {
            lines.push((' ', ma[i]));
            (i, j) = (i + 1, j + 1);
        } else if j == mb.len() || i < ma.len() && best[i + 1][j] >= best[i][j + 1] {
            lines.push(('-', ma[i]));
            i += 1;
        } else {
            lines.push(('+', mb[j]));
            j += 1;
        }
    }
    lines.extend(a[a.len() - end..].iter().map(|l| (' ', *l)));
    let mut out = format!("--- {file}\n+++ {file}\n");
    let changed: Vec<usize> = (0..lines.len()).filter(|&n| lines[n].0 != ' ').collect();
    let mut n = 0;
    while n < changed.len() {
        let first = n;
        while n + 1 < changed.len() && changed[n + 1] - changed[n] <= 6 {
            n += 1;
        }
        let (from, to) = (changed[first].saturating_sub(3), (changed[n] + 4).min(lines.len()));
        let count = |upto: &[(char, &str)], skip: char| upto.iter().filter(|l| l.0 != skip).count();
        let (h, before) = (&lines[from..to], &lines[..from]);
        out += &format!("@@ -{},{} +{},{} @@\n", count(before, '+') + 1, count(h, '+'), count(before, '-') + 1, count(h, '-'));
        h.iter().for_each(|(c, l)| out += &format!("{c}{l}\n"));
        n += 1;
    }
    out
}
