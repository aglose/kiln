//! The values in effect as a flat list, each with the place it comes from: what `tandoor show` prints, what an edit
//! compares before and after.

use crate::diag::Diag;
use crate::eval::{literal, Item, Origin, Rec, Val};
use crate::project::{Evaluated, ModuleSource};
use crate::syntax::{quote, Document, Kind, Value};
use serde_json::{json, Map, Value as Json};

#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    /// `dependencies.implementation[1]`, `flavors["demo"].dimension`, `hilt.aggregate`; an edit takes the same.
    pub path: String,
    /// As the build file writes it; `{}` for a block that is on, `[]` or `[:]` for something empty.
    pub value: String,
    pub file: String,
    pub line: u32,
    /// `file`, `schema`, `default trait Android`, or `preset featureImpl`.
    pub by: String,
}

impl<'a> Evaluated<'a> {
    /// The values in effect of a module, in the order of the schema.
    pub fn shown(&self, module: usize) -> Vec<Shown> {
        let mut out = vec![];
        if let Some((rec, _)) = &self.modules[module] {
            self.rec(rec, "", &self.sources.modules[module].doc, &mut out);
        }
        out
    }

    /// The same of the project itself, without its defaults and presets.
    pub fn shown_project(&self) -> Vec<Shown> {
        let mut out = vec![];
        if let Some(rec) = &self.project {
            self.rec(rec, "", &self.sources.project, &mut out);
        }
        out
    }

    fn add(&self, path: &str, value: String, at: Origin, doc: &'a Document, out: &mut Vec<Shown>) {
        let (file, line) = self.place(doc, at);
        out.push(Shown { path: path.into(), value, file: file.into(), line, by: self.rules.who(self.s, at.by) });
    }

    fn rec(&self, r: &Rec<'a>, path: &str, doc: &'a Document, out: &mut Vec<Shown>) {
        let scope = &self.s.scopes[r.scope];
        let join = |name: &str| if path.is_empty() { name.to_string() } else { format!("{path}.{name}") };
        for (i, item) in &r.props {
            self.item(item, &join(&scope.props[*i].name), doc, out);
        }
        for e in &r.exts {
            let path = join(&self.s.scopes[e.scope].block);
            self.add(&path, "{}".into(), e.at, doc, out);
            self.rec(e, &path, doc, out);
        }
    }

    fn item(&self, item: &Item<'a>, path: &str, doc: &'a Document, out: &mut Vec<Shown>) {
        match &item.val {
            Val::One(v) => self.add(path, literal(v), item.at, doc, out),
            Val::List { items, .. } if items.is_empty() => self.add(path, "[]".into(), item.at, doc, out),
            Val::List { items, .. } => items.iter().enumerate().for_each(|(n, i)| self.item(i, &format!("{path}[{n}]"), doc, out)),
            Val::Map { entries, .. } if entries.is_empty() => self.add(path, "[:]".into(), item.at, doc, out),
            Val::Map { entries, .. } => entries.iter().for_each(|(k, i)| self.item(i, &format!("{path}[{}]", key(k)), doc, out)),
            Val::Rec(r) => {
                let before = out.len();
                self.rec(r, path, doc, out);
                if out.len() == before {
                    self.add(path, "{}".into(), item.at, doc, out);
                }
            }
            Val::Rules => {}
        }
    }

    /// Everything for tools, with every error there is:
    /// `{"project": [values], "modules": [{"path", "dir", "file", "kind", "preset", "values": [value]}], "errors": [...]}`,
    /// a value being `{"path", "value", "from": "file:line", "by"}`. Text is a JSON string, a symbol one with its colon.
    pub fn json(&self) -> Json {
        let values = |all: Vec<Shown>| -> Json {
            all.into_iter().map(|v| json!({"path": v.path, "value": plain_json(&v.value), "from": format!("{}:{}", v.file, v.line), "by": v.by})).collect()
        };
        let module = |(n, m): (usize, &ModuleSource)| {
            let mut o = Map::new();
            o.insert("path".into(), json!(m.path));
            o.insert("dir".into(), json!(m.dir));
            o.insert("file".into(), json!(m.doc.file));
            if let Some((rec, preset)) = &self.modules[n] {
                o.insert("kind".into(), json!(self.s.scopes[rec.scope].block));
                o.insert("preset".into(), preset.map_or(Json::Null, |p| json!(self.rules.presets[p].name)));
            }
            o.insert("values".into(), values(self.shown(n)));
            Json::Object(o)
        };
        let mut errors = self.errors.clone();
        if errors.is_empty() {
            errors = self.project().err().unwrap_or_default();
        }
        json!({
            "project": values(self.shown_project()),
            "modules": self.sources.modules.iter().enumerate().map(module).collect::<Vec<_>>(),
            "errors": errors_json(&errors),
        })
    }
}

pub fn errors_json(errors: &[Diag]) -> Json {
    errors.iter().map(|e| json!({"file": e.file, "line": e.line, "column": e.column, "message": e.message, "fix": e.hint})).collect()
}

/// A key in quotes, however the file writes it, so that a path has one form.
pub(crate) fn key(k: &Value) -> String {
    match &k.kind {
        Kind::Ident(s) | Kind::Str(s) => quote(s),
        _ => literal(k),
    }
}

/// Numbers, booleans and text as JSON has them; all else as the build file writes it.
fn plain_json(literal: &str) -> Json {
    match crate::syntax::parse_value(literal).map(|v| v.kind) {
        Ok(Kind::Bool(b)) => json!(b),
        Ok(Kind::Int(i)) => json!(i),
        Ok(Kind::Str(s)) => json!(s),
        _ => json!(literal),
    }
}
