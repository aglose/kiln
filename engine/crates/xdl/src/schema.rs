//! Reads a schema (`.xdls`): which blocks and properties exist, their types, and their documentation.
//!
//! Tandoor's own schema is `tandoor.xdls`, embedded here. The reader takes any schema that stays in one package and uses no
//! `import` and no `matches` pattern; those are errors, not ignored.

use crate::diag::Diag;
use crate::syntax::{doc_lines, fail, Document, Fail, Kind, Parser, Pos, Value, T};
use std::collections::HashMap;
use std::sync::OnceLock;

/// The schema of `tandoor.xdl`, as text.
pub const TANDOOR: &str = include_str!("tandoor.xdls");

pub type Id = usize;

pub struct Schema {
    pub doc: Document,
    pub scopes: Vec<Scope>,
    pub aliases: Vec<Alias>,
    names: HashMap<Box<str>, Def>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Def {
    Scope(Id),
    Alias(Id),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScopeKind {
    Root,
    Record,
    Trait,
    Extension,
}

impl ScopeKind {
    pub fn name(self) -> &'static str {
        match self {
            ScopeKind::Root => "root",
            ScopeKind::Record => "record",
            ScopeKind::Trait => "trait",
            ScopeKind::Extension => "extension",
        }
    }
}

/// Something with properties: a root, a record, a trait, or an extension.
pub struct Scope {
    pub kind: ScopeKind,
    pub name: Box<str>,
    /// How a file writes it: the block name of a root or an extension, the type name of a record or a trait.
    pub block: Box<str>,
    pub doc: String,
    /// Every trait it carries.
    pub traits: Vec<Id>,
    /// Its own properties, then those of its traits.
    pub props: Vec<PropDef>,
    /// The extensions that can stand in it, in the order of the schema.
    pub exts: Vec<Id>,
    /// Of an extension: the blocks it is for (any of them), and the traits those must carry (all of them).
    pub bodies: Vec<Id>,
    pub needs: Vec<Id>,
    pub closed: bool,
    pub at: Pos,
}

pub struct PropDef {
    pub name: Box<str>,
    pub ty: Ty,
    /// `Type?`: it can be left out.
    pub optional: bool,
    pub default: Option<Value>,
    pub doc: String,
    /// The trait it comes from.
    pub from: Option<Id>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prim {
    Bool,
    Int,
    Float,
    Str,
    Sym,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Ty {
    Prim(Prim),
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Scope(Id),
    /// A union or a restricted type; other aliases are replaced by what they stand for.
    Alias(Id),
    /// A rule in `defaults` or `presets`.
    Rule,
}

pub struct Alias {
    pub name: Box<str>,
    pub doc: String,
    pub body: Body,
}

pub enum Body {
    /// Its branches, with those of unions inside it, and their documentation.
    Union(Vec<(Ty, String)>),
    Refined(Prim, Pred),
    Same(Ty),
}

/// What `where` demands.
#[derive(Clone)]
pub enum Pred {
    In(Vec<Value>),
    Range(f64, f64),
    Length(i64, i64),
    /// `it > 0` and its relatives.
    Compare(Box<str>, i64),
}

impl Prim {
    pub fn name(self) -> &'static str {
        match self {
            Prim::Bool => "Bool",
            Prim::Int => "Int",
            Prim::Float => "Float",
            Prim::Str => "String",
            Prim::Sym => "Symbol",
        }
    }

    pub fn takes(self, v: &Value) -> bool {
        matches!(
            (self, &v.kind),
            (Prim::Bool, Kind::Bool(_)) | (Prim::Int, Kind::Int(_)) | (Prim::Float, Kind::Float(_)) | (Prim::Sym, Kind::Sym(_))
        ) || self == Prim::Str && matches!(v.kind, Kind::Str(_) | Kind::Ident(_))
    }
}

impl Pred {
    pub fn holds(&self, v: &Value) -> bool {
        let number = |v: &Value| match &v.kind {
            Kind::Int(i) => Some(*i as f64),
            Kind::Float(f) => f.parse().ok(),
            _ => None,
        };
        match self {
            Pred::In(set) => set.iter().any(|s| s.same(v)),
            Pred::Range(lo, hi) => number(v).is_some_and(|n| n >= *lo && n <= *hi),
            Pred::Length(lo, hi) => match &v.kind {
                Kind::Str(s) | Kind::Ident(s) | Kind::Sym(s) => (*lo..=*hi).contains(&(s.chars().count() as i64)),
                _ => false,
            },
            Pred::Compare(op, n) => number(v).is_some_and(|v| match &**op {
                ">" => v > *n as f64,
                ">=" => v >= *n as f64,
                "<" => v < *n as f64,
                "<=" => v <= *n as f64,
                _ => v == *n as f64,
            }),
        }
    }
}

// What the file says, before names are looked up.
enum RawTy {
    Name(Box<str>, Pos),
    List(Box<RawTy>),
    Map(Box<RawTy>, Box<RawTy>),
}

enum RawBody {
    Union(Vec<(RawTy, String)>),
    Refined(RawTy, Pred),
}

struct RawScope {
    scope: Scope,
    with: Vec<(Box<str>, Pos)>,
    targets: Vec<(Box<str>, Pos)>,
    props: Vec<(PropDef, RawTy)>,
}

type Names = Vec<(Box<str>, Pos)>;

struct Reader<'a> {
    p: Parser<'a>,
    s: &'a str,
}

impl Schema {
    /// Tandoor's schema. It is part of the program, so a mistake in it is a bug that the first test finds.
    pub fn tandoor() -> &'static Schema {
        static SCHEMA: OnceLock<Schema> = OnceLock::new();
        SCHEMA.get_or_init(|| Schema::parse("tandoor.xdls", TANDOOR).unwrap_or_else(|e| panic!("{e}")))
    }

    pub fn parse(file: &str, text: &str) -> Result<Schema, Diag> {
        let doc = Document::unread(file, text.into());
        let mut r = Reader { p: Parser::new(text), s: text };
        let raw = r.file().map_err(|f| doc.error(f.at, f.message, f.hint))?;
        Schema::link(doc, raw.0, raw.1)
    }

    pub fn find(&self, name: &str) -> Option<Def> {
        self.names.get(name).copied()
    }

    /// A root, trait, record or extension by its name in the schema.
    pub fn scope(&self, name: &str) -> Option<Id> {
        match self.find(name) {
            Some(Def::Scope(i)) => Some(i),
            _ => None,
        }
    }

    pub fn root(&self, block: &str) -> Option<Id> {
        self.scopes.iter().position(|s| s.kind == ScopeKind::Root && *s.block == *block)
    }

    pub fn roots(&self) -> impl Iterator<Item = &Scope> {
        self.scopes.iter().filter(|s| s.kind == ScopeKind::Root)
    }

    /// Whether extension `e` can stand in a scope with these traits; `body` is the scope itself, or none for a rule
    /// about traits, which must hold for whatever carries them.
    pub fn applies(&self, e: Id, body: Option<Id>, traits: &[Id]) -> bool {
        let e = &self.scopes[e];
        e.needs.iter().all(|t| traits.contains(t)) && (e.bodies.is_empty() || body.is_some_and(|b| e.bodies.contains(&b)))
    }

    /// A type as the schema writes it.
    pub fn ty_name(&self, ty: &Ty) -> String {
        match ty {
            Ty::Prim(p) => p.name().into(),
            Ty::List(e) => format!("[{}]", self.ty_name(e)),
            Ty::Map(k, v) => format!("[{}: {}]", self.ty_name(k), self.ty_name(v)),
            Ty::Scope(i) => self.scopes[*i].name.to_string(),
            Ty::Alias(i) => self.aliases[*i].name.to_string(),
            Ty::Rule => "default".into(),
        }
    }

    pub fn union(&self, ty: &Ty) -> Option<&[(Ty, String)]> {
        match ty {
            Ty::Alias(i) => match &self.aliases[*i].body {
                Body::Union(b) => Some(b),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn pred_text(pred: &Pred) -> String {
        match pred {
            Pred::In(set) => {
                let set: Vec<_> = set.iter().map(crate::eval::literal).collect();
                format!("it in [{}]", set.join(", "))
            }
            Pred::Range(lo, hi) => format!("it in {lo}..{hi}"),
            Pred::Length(lo, hi) => format!("length in {lo}..{hi}"),
            Pred::Compare(op, n) => format!("it {op} {n}"),
        }
    }

    fn link(doc: Document, raw: Vec<RawScope>, aliases: Vec<(Box<str>, String, Pos, RawBody)>) -> Result<Schema, Diag> {
        let mut names: HashMap<Box<str>, Def> = HashMap::new();
        let all = raw.iter().enumerate().map(|(i, r)| (&r.scope.name, r.scope.at, Def::Scope(i)));
        let all = all.chain(aliases.iter().enumerate().map(|(i, a)| (&a.0, a.2, Def::Alias(i))));
        for (name, at, def) in all {
            if names.insert(name.clone(), def).is_some() {
                return Err(doc.error(at, format!("'{name}' is declared twice"), ""));
            }
        }
        // Transparent aliases first, so that every type points at what it stands for.
        let same: HashMap<&str, &RawTy> = aliases
            .iter()
            .filter_map(|a| match &a.3 {
                RawBody::Union(b) if b.len() == 1 => Some((&*a.0, &b[0].0)),
                _ => None,
            })
            .collect();
        fn ty(raw: &RawTy, names: &HashMap<Box<str>, Def>, same: &HashMap<&str, &RawTy>, depth: u32) -> Result<Ty, (Pos, String)> {
            Ok(match raw {
                RawTy::List(e) => Ty::List(Box::new(ty(e, names, same, depth)?)),
                RawTy::Map(k, v) => Ty::Map(Box::new(ty(k, names, same, depth)?), Box::new(ty(v, names, same, depth)?)),
                RawTy::Name(n, at) => match &**n {
                    "Bool" => Ty::Prim(Prim::Bool),
                    "Int" => Ty::Prim(Prim::Int),
                    "Float" => Ty::Prim(Prim::Float),
                    "String" => Ty::Prim(Prim::Str),
                    "Symbol" => Ty::Prim(Prim::Sym),
                    "default" => Ty::Rule,
                    n => match (same.get(n), names.get(n)) {
                        (Some(_), _) if depth > 50 => return Err((*at, format!("type '{n}' stands for itself"))),
                        (Some(raw), _) => ty(raw, names, same, depth + 1)?,
                        (_, Some(Def::Scope(i))) => Ty::Scope(*i),
                        (_, Some(Def::Alias(i))) => Ty::Alias(*i),
                        _ => return Err((*at, format!("unknown type '{n}'{}", crate::diag::mean(n, names.keys())))),
                    },
                },
            })
        }
        let to_ty = |raw: &RawTy| ty(raw, &names, &same, 0).map_err(|(at, m)| doc.error(at, m, ""));

        let mut linked = vec![];
        for (name, about, _, body) in &aliases {
            let body = match body {
                RawBody::Refined(base, pred) => match to_ty(base)? {
                    Ty::Prim(p) => Body::Refined(p, pred.clone()),
                    _ => return Err(doc.error(0, format!("type '{name}': only a primitive type can have a `where`"), "")),
                },
                RawBody::Union(b) if b.len() == 1 => Body::Same(to_ty(&b[0].0)?),
                RawBody::Union(b) => Body::Union(b.iter().map(|(t, d)| Ok((to_ty(t)?, d.clone()))).collect::<Result<_, Diag>>()?),
            };
            linked.push(Alias { name: name.clone(), doc: about.clone(), body });
        }
        // A union inside a union adds its branches.
        fn flat(ty: &Ty, about: &str, aliases: &[Alias], out: &mut Vec<(Ty, String)>, depth: u32) {
            match ty {
                Ty::Alias(i) if depth < 50 => match &aliases[*i].body {
                    Body::Union(b) => b.iter().for_each(|(t, d)| flat(t, if d.is_empty() { about } else { d }, aliases, out, depth + 1)),
                    _ => out.push((ty.clone(), about.into())),
                },
                _ if out.iter().any(|(t, _)| t == ty) => {}
                _ => out.push((ty.clone(), about.into())),
            }
        }
        let mut unions = vec![];
        for (i, a) in linked.iter().enumerate() {
            if let Body::Union(_) = a.body {
                let mut out = vec![];
                flat(&Ty::Alias(i), "", &linked, &mut out, 0);
                unions.push((i, out));
            }
        }
        for (i, u) in unions {
            linked[i].body = Body::Union(u);
        }
        let kinds: Vec<ScopeKind> = raw.iter().map(|r| r.scope.kind).collect();
        let scope_named = |n: &str, at: Pos| match names.get(n) {
            Some(Def::Scope(i)) => Ok(*i),
            _ => Err(doc.error(at, format!("unknown name '{n}'{}", crate::diag::mean(n, names.keys())), "")),
        };
        let mut withs: Vec<Vec<Id>> = vec![];
        for r in &raw {
            let mut w = vec![];
            for (n, at) in &r.with {
                let i = scope_named(n, *at)?;
                if kinds[i] != ScopeKind::Trait {
                    return Err(doc.error(*at, format!("'{n}' is a {}, not a trait", kinds[i].name()), ""));
                }
                w.push(i);
            }
            withs.push(w);
        }
        // The traits of traits, too.
        let mut carried: Vec<Vec<Id>> = vec![];
        for i in 0..raw.len() {
            let mut all: Vec<Id> = vec![];
            let mut todo = withs[i].clone();
            todo.reverse();
            while let Some(t) = todo.pop() {
                if t != i && !all.contains(&t) {
                    all.push(t);
                    todo.extend(withs[t].iter().rev());
                }
            }
            carried.push(all);
        }
        let mut own: Vec<Vec<(PropDef, Id)>> = vec![];
        let mut scopes = vec![];
        for (i, r) in raw.into_iter().enumerate() {
            let mut props = vec![];
            for (mut p, raw) in r.props {
                p.ty = to_ty(&raw)?;
                props.push((p, i));
            }
            own.push(props);
            let mut s = r.scope;
            for (n, at) in &r.targets {
                let t = scope_named(n, *at)?;
                if kinds[t] == ScopeKind::Trait { s.needs.push(t) } else { s.bodies.push(t) }
            }
            scopes.push(s);
        }
        for i in 0..scopes.len() {
            let from = std::iter::once(i).chain(carried[i].iter().copied());
            let mut props: Vec<PropDef> = vec![];
            for t in from {
                for (p, _) in &own[t] {
                    if let Some(q) = props.iter().find(|q| q.name == p.name) {
                        let other = q.from.unwrap_or(i);
                        let m = format!("'{}' has property '{}' twice, from '{}' and '{}'", scopes[i].name, p.name, scopes[other].name, scopes[t].name);
                        return Err(doc.error(scopes[i].at, m, ""));
                    }
                    props.push(PropDef {
                        name: p.name.clone(),
                        ty: p.ty.clone(),
                        optional: p.optional,
                        default: p.default.clone(),
                        doc: p.doc.clone(),
                        from: (t != i).then_some(t),
                    });
                }
            }
            scopes[i].props = props;
        }
        for (s, c) in scopes.iter_mut().zip(carried) {
            s.traits = c;
        }
        let mut schema = Schema { doc, scopes, aliases: linked, names };
        for i in 0..schema.scopes.len() {
            let s = &schema.scopes[i];
            let of_trait = s.kind == ScopeKind::Trait;
            let mut traits = s.traits.clone();
            if of_trait {
                traits.push(i);
            }
            let exts = (0..schema.scopes.len())
                .filter(|&e| schema.scopes[e].kind == ScopeKind::Extension && !s.closed && schema.applies(e, (!of_trait).then_some(i), &traits))
                .collect::<Vec<_>>();
            for (n, &e) in exts.iter().enumerate() {
                let block = &schema.scopes[e].block;
                if s.props.iter().any(|p| p.name == *block) || exts[..n].iter().any(|&o| schema.scopes[o].block == *block) {
                    let m = format!("in '{}', the name '{block}' of extension '{}' is taken", s.name, schema.scopes[e].name);
                    return Err(schema.doc.error(schema.scopes[e].at, m, ""));
                }
            }
            schema.scopes[i].exts = exts;
        }
        Ok(schema)
    }
}

type RawSchema = (Vec<RawScope>, Vec<(Box<str>, String, Pos, RawBody)>);

impl Reader<'_> {
    fn is(&self, c: &str) -> bool {
        self.p.shown() == c
    }

    fn take(&mut self, c: &str) -> bool {
        let yes = self.is(c);
        if yes {
            self.p.advance();
        }
        yes
    }

    fn need(&mut self, c: &str) -> Result<(), Fail> {
        if self.take(c) {
            return Ok(());
        }
        fail(self.p.t.start, format!("expected '{c}', got '{}'", self.p.shown()), "")
    }

    fn word(&mut self) -> Result<(Box<str>, Pos), Fail> {
        let message = format!("expected a name, got '{}'", self.p.shown());
        let t = self.p.name(&message)?;
        Ok((self.p.text(t).into(), t.start))
    }

    fn about(&mut self) -> String {
        let doc = self.p.doc();
        self.p.newlines();
        doc.map(|d| doc_lines(d.text(self.s)).collect::<Vec<_>>().join("\n")).unwrap_or_default()
    }

    fn file(&mut self) -> Result<RawSchema, Fail> {
        let (mut scopes, mut aliases) = (vec![], vec![]);
        self.p.newlines();
        while self.p.t.t != T::Eof {
            let doc = self.about();
            let at = self.p.t.start;
            let closed = self.take("closed");
            let (word, _) = self.word()?;
            let kind = match &*word {
                "package" => {
                    self.p.advance();
                    while self.take(".") {
                        self.p.advance();
                    }
                    self.p.newlines();
                    continue;
                }
                "import" => return fail(at, "a schema of Tandoor is one file; 'import' is outside its subset", ""),
                "type" => {
                    let (name, _) = self.word()?;
                    self.p.newlines();
                    self.need("=")?;
                    let body = self.alias()?;
                    aliases.push((name, doc, at, body));
                    self.p.newlines();
                    continue;
                }
                "root" => ScopeKind::Root,
                "record" => ScopeKind::Record,
                "trait" => ScopeKind::Trait,
                "extension" => ScopeKind::Extension,
                _ => return fail(at, format!("unexpected '{word}'; expected root, record, trait, extension or type"), ""),
            };
            let (name, _) = self.word()?;
            let with = if self.take("with") { self.names()? } else { vec![] };
            let targets = if self.take("for") { self.names()? } else { vec![] };
            self.p.newlines();
            let mut block = name.clone();
            let mut props = vec![];
            if self.take("{") {
                self.p.separators();
                if matches!(kind, ScopeKind::Root | ScopeKind::Extension) {
                    self.about();
                    block = self.word()?.0;
                    self.need("{")?;
                    props = self.props()?;
                    self.p.separators();
                    self.need("}")?;
                } else {
                    props = self.props()?;
                }
            }
            let scope = Scope {
                kind,
                name,
                block,
                doc,
                traits: vec![],
                props: vec![],
                exts: vec![],
                bodies: vec![],
                needs: vec![],
                closed,
                at,
            };
            scopes.push(RawScope { scope, with, targets, props });
            self.p.newlines();
        }
        Ok((scopes, aliases))
    }

    fn names(&mut self) -> Result<Names, Fail> {
        let mut names = vec![];
        loop {
            self.p.newlines();
            names.push(self.word()?);
            self.p.newlines();
            if !self.take("&") {
                return Ok(names);
            }
        }
    }

    /// To `}`, which it takes.
    fn props(&mut self) -> Result<Vec<(PropDef, RawTy)>, Fail> {
        let mut props = vec![];
        loop {
            self.p.separators();
            if self.take("}") {
                return Ok(props);
            }
            let doc = self.about();
            let (name, _) = self.word()?;
            self.need(":")?;
            let ty = self.ty()?;
            let optional = self.take("?");
            let default = if self.take("=") { Some(self.p.value()?) } else { None };
            props.push((PropDef { name, ty: Ty::Rule, optional, default, doc, from: None }, ty));
        }
    }

    fn ty(&mut self) -> Result<RawTy, Fail> {
        if self.take("[") {
            let first = self.ty()?;
            let ty = if self.take(":") {
                RawTy::Map(Box::new(first), Box::new(self.ty()?))
            } else {
                RawTy::List(Box::new(first))
            };
            self.need("]")?;
            return Ok(ty);
        }
        let (n, at) = self.word()?;
        Ok(RawTy::Name(n, at))
    }

    fn alias(&mut self) -> Result<RawBody, Fail> {
        let mut branches = vec![];
        self.p.newlines();
        self.take("|");
        loop {
            self.p.newlines();
            let doc = self.about();
            // A `|` may also end the list.
            if !matches!(self.p.t.t, T::Ident | T::LBracket) {
                break;
            }
            let ty = self.ty()?;
            if self.is("where") {
                self.p.advance();
                let pred = self.pred()?;
                return Ok(RawBody::Refined(ty, pred));
            }
            branches.push((ty, doc));
            // The next branch can start on the next line with `|`, so look past the newlines.
            if self.p.t.t == T::Newline && !self.s[self.p.t.end as usize..].starts_with('|') {
                break;
            }
            self.p.newlines();
            if !self.take("|") {
                break;
            }
            // A closing `|` is followed by an empty line or a declaration, not by a branch.
            if self.p.t.t == T::Newline {
                let rest = self.s[self.p.t.end as usize..].trim_start_matches(|c: char| c != '\n' && c.is_whitespace());
                let word = rest.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
                if matches!(word, "root" | "record" | "trait" | "extension" | "type" | "closed") {
                    break;
                }
            }
        }
        Ok(RawBody::Union(branches))
    }

    fn pred(&mut self) -> Result<Pred, Fail> {
        let at = self.p.t.start;
        let (subject, _) = self.word()?;
        if &*subject == "length" {
            self.need("in")?;
            let (lo, hi) = self.range()?;
            return Ok(Pred::Length(lo as i64, hi as i64));
        }
        if &*subject != "it" {
            return fail(at, format!("expected 'it' or 'length', got '{subject}'"), "");
        }
        if self.take("in") {
            if self.p.t.t == T::LBracket {
                return match self.p.value()?.kind {
                    Kind::List(set) => Ok(Pred::In(set)),
                    _ => fail(at, "expected a list after 'in'", ""),
                };
            }
            let (lo, hi) = self.range()?;
            return Ok(Pred::Range(lo, hi));
        }
        if self.is("matches") {
            return fail(at, "'matches' is outside Tandoor's subset of the schema language", "use `it in [...]` or `length in ...`");
        }
        let mut op = String::new();
        while matches!(self.p.shown(), ">" | "<" | "=") {
            op.push_str(self.p.shown());
            self.p.advance();
        }
        let v = self.p.value()?;
        match (op.as_str(), &v.kind) {
            ("==", Kind::Sym(_) | Kind::Str(_)) => Ok(Pred::In(vec![v])),
            (">" | ">=" | "<" | "<=" | "==", Kind::Int(i)) => Ok(Pred::Compare(op.into(), *i)),
            _ => fail(at, "this condition is outside Tandoor's subset of the schema language", ""),
        }
    }

    fn range(&mut self) -> Result<(f64, f64), Fail> {
        let number = |r: &mut Self| match r.p.value()? {
            Value { kind: Kind::Int(i), .. } => Ok(i as f64),
            Value { kind: Kind::Float(f), .. } => Ok(f.parse().unwrap_or(f64::NAN)),
            v => fail(v.span.start, "expected a number", ""),
        };
        let lo = number(self)?;
        self.need(".")?;
        self.need(".")?;
        Ok((lo, number(self)?))
    }
}
