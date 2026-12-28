//! Combines a module's file with the project's defaults and presets into the values in effect.
//!
//! The rules are XDL's (`docs/specs/composable-defaults-spec.md` and `presets-spec.md` of the reference), for one
//! project file and one file per module. From low to high: what the schema says, the defaults, the preset, the file
//! itself. Among defaults the longer path wins, then the head: a trait, then several traits, then an extension or a
//! record, then a root. A preset on a preset lies below what it adds to. Two different values of the same rank are an
//! error, never a guess.
//!
//! [`check`] judges each text once against the schema; [`Merge`] then combines and only reports what shows in the
//! result: a missing value, or a conflict. Every value in effect keeps its place in the text.

use crate::diag::{mean, Diag};
use crate::schema::{Body, Id, Pred, Prim, Schema, ScopeKind, Ty};
use crate::syntax::{is_name, quote, Block, Document, Entry, Kind, Pos, Span, Value};

/// Who wrote a value: the schema, the module's own file, or a default or a preset by its number in [`Rules`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum By {
    Schema,
    File,
    Default(u16),
    Preset(u16),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Origin {
    pub by: By,
    /// In the schema, the module's file or the project file, as `by` says.
    pub pos: Pos,
}

/// A value in effect.
#[derive(Debug, Clone)]
pub struct Item<'a> {
    pub val: Val<'a>,
    /// Its type; of a union, the branch it took.
    pub ty: &'a Ty,
    pub at: Origin,
}

#[derive(Debug, Clone)]
pub enum Val<'a> {
    One(&'a Value),
    /// `mixed` when it was put together, so that its elements can have different origins.
    List { items: Vec<Item<'a>>, mixed: bool },
    Map { entries: Vec<(&'a Value, Item<'a>)>, mixed: bool },
    Rec(Rec<'a>),
    /// A list of rules or a table of presets; [`Rules`] has them.
    Rules,
}

/// A block in effect.
#[derive(Debug, Clone)]
pub struct Rec<'a> {
    pub scope: Id,
    /// By their number in the schema, in its order; what is not set is not here.
    pub props: Vec<(usize, Item<'a>)>,
    /// The extensions switched on, in the order of the schema.
    pub exts: Vec<Rec<'a>>,
    pub at: Origin,
}

impl<'a> Rec<'a> {
    pub fn get(&self, s: &Schema, name: &str) -> Option<&Item<'a>> {
        let i = s.scopes[self.scope].props.iter().position(|p| &*p.name == name)?;
        self.props.iter().find(|p| p.0 == i).map(|p| &p.1)
    }

    pub fn ext(&self, s: &Schema, block: &str) -> Option<&Rec<'a>> {
        self.exts.iter().find(|e| &*s.scopes[e.scope].block == block)
    }
}

/// The defaults and presets of the project file.
pub struct Rules<'a> {
    pub doc: Option<&'a Document>,
    pub defaults: Vec<Default<'a>>,
    pub presets: Vec<Preset<'a>>,
    /// Per scope of the schema: the defaults about it with their rank, lowest first.
    by_scope: Vec<Vec<(u32, u16)>>,
}

pub struct Default<'a> {
    pub block: &'a Block,
    target: Target,
}

#[derive(Clone, PartialEq, Debug)]
enum Target {
    One(Id),
    Traits(Vec<Id>),
}

pub struct Preset<'a> {
    pub name: &'a str,
    pub key: Span,
    pub block: &'a Block,
    /// The root, extension or record it is for; none when its text is wrong, and that has been reported.
    pub target: Option<Id>,
    /// The preset it adds to.
    pub base: Option<usize>,
}

impl<'a> Rules<'a> {
    pub fn none(s: &Schema) -> Rules<'a> {
        Rules { doc: None, defaults: vec![], presets: vec![], by_scope: vec![vec![]; s.scopes.len()] }
    }

    /// Reads and checks the rules in the root block of `doc`.
    pub fn read(s: &'a Schema, doc: &'a Document, tandoor: bool, out: &mut Vec<Diag>) -> Rules<'a> {
        let mut rules = Rules { doc: Some(doc), ..Rules::none(s) };
        let Some(block) = doc.blocks.first() else { return rules };
        let Some(root) = s.root(&block.head_text()) else { return rules };
        let (mut heads, mut table): (&[Value], &[Entry]) = (&[], &[]);
        for p in &block.props {
            let Some(d) = s.scopes[root].props.iter().find(|d| d.name == p.name.text) else { continue };
            match (&d.ty, &p.value.kind) {
                (Ty::List(e), Kind::List(l)) if **e == Ty::Rule => heads = l,
                (Ty::Map(_, e), Kind::Map(m)) if **e == Ty::Rule => table = m,
                _ => {}
            }
        }
        rules.read_presets(s, doc, table, out);
        for h in heads {
            let Kind::Block(b) = &h.kind else {
                out.push(doc.error(h.span.start, "expected a rule such as 'Android { ... }'", ""));
                continue;
            };
            if let Some(target) = rules.target(s, doc, b, out) {
                rules.defaults.push(Default { block: b, target });
            }
        }
        for (i, d) in rules.defaults.iter().enumerate() {
            let rank = match &d.target {
                Target::Traits(t) => u32::from(t.len() > 1),
                Target::One(id) if s.scopes[*id].kind == ScopeKind::Root => 3,
                Target::One(_) => 2,
            };
            for (id, scope) in s.scopes.iter().enumerate() {
                let hit = match &d.target {
                    Target::One(t) => *t == id,
                    Target::Traits(t) => scope.kind != ScopeKind::Trait && t.iter().all(|t| scope.traits.contains(t)),
                };
                if hit {
                    rules.by_scope[id].push((rank, i as u16));
                }
            }
        }
        rules.by_scope.iter_mut().for_each(|r| r.sort());

        let mut check = Check { s, rules: &rules, doc, out, mode: Mode::Default, tandoor };
        for d in &rules.defaults {
            match &d.target {
                Target::One(t) => check.block(&Scoped::of(s, *t), d.block),
                Target::Traits(t) => check.block(&Scoped::traits(s, t), d.block),
            }
        }
        check.mode = Mode::Preset;
        for p in &rules.presets {
            if let Some(t) = p.target {
                check.block(&Scoped::of(s, t), p.block);
            }
        }
        rules
    }

    fn target(&self, s: &Schema, doc: &Document, b: &Block, out: &mut Vec<Diag>) -> Option<Target> {
        let mut traits = vec![];
        if b.head.is_empty() {
            out.push(doc.error(b.span.start, "a rule in 'defaults' needs a head that says what it is for", "write for example `Android { ... }` or `androidLibrary { ... }`"));
            return None;
        }
        for h in &b.head {
            if h.text.contains('.') {
                out.push(doc.error(h.span.start, format!("'{}': names with a package are outside Tandoor's subset", h.text), "write the name alone"));
                return None;
            }
            if let Some(i) = self.preset(&h.text) {
                let m = format!("preset '{}' cannot head a defaults rule; a defaults rule names a root, extension, record or trait, and only another preset can refine a preset", h.text);
                let head = self.presets[i].block.head_text();
                out.push(doc.error(h.span.start, m, format!("write `{head} {{ ... }}`")));
                return None;
            }
            let matches: Vec<Id> = heads(s, &h.text);
            if matches.len() > 1 {
                let names: Vec<_> = matches.iter().map(|&i| format!("{} {}", s.scopes[i].kind.name(), s.scopes[i].name)).collect();
                out.push(doc.error(h.span.start, format!("ambiguous target '{}' in a defaults rule; it matches {}", h.text, names.join(", ")), "write the name of the type, not of its block"));
                return None;
            }
            let Some(&id) = matches.first() else {
                let names = s.scopes.iter().flat_map(|s| [&*s.block, &*s.name]);
                out.push(doc.error(h.span.start, format!("unknown target '{}' in a defaults rule{}", h.text, mean(&h.text, names)), ""));
                return None;
            };
            if s.scopes[id].kind == ScopeKind::Trait {
                traits.push(id);
            } else if b.head.len() == 1 {
                return Some(Target::One(id));
            } else {
                let m = format!("{} '{}' cannot be combined in a trait intersection", s.scopes[id].kind.name(), h.text);
                out.push(doc.error(h.span.start, m, ""));
                return None;
            }
        }
        Some(Target::Traits(traits))
    }

    fn read_presets(&mut self, s: &'a Schema, doc: &'a Document, table: &'a [Entry], out: &mut Vec<Diag>) {
        for e in table {
            let (Kind::Ident(name) | Kind::Str(name)) = &e.key.kind else {
                out.push(doc.error(e.key.span.start, "the name of a preset is text", ""));
                continue;
            };
            if !is_name(name) {
                out.push(doc.error(e.key.span.start, format!("preset name '{name}' is not an invocable identifier"), "use letters, digits, '-' and '_'"));
                continue;
            }
            if self.preset(name).is_some() {
                out.push(doc.error(e.key.span.start, format!("duplicate map key \"{name}\""), ""));
                continue;
            }
            if let Some(o) = s.scopes.iter().find(|s| *s.block == **name && matches!(s.kind, ScopeKind::Root | ScopeKind::Extension)) {
                let m = format!("preset '{name}' is shadowed by {} block name '{name}' and can never be invoked or referenced", o.kind.name());
                out.push(doc.error(e.key.span.start, m, "give the preset another name"));
                continue;
            }
            match &e.value.kind {
                Kind::Block(b) if !b.head.is_empty() => {
                    self.presets.push(Preset { name, key: e.key.span, block: b, target: None, base: None })
                }
                _ => out.push(doc.error(e.value.span.start, format!("preset '{name}' needs a head that says what it is for"), format!("write for example `{name}: androidLibrary {{ ... }}`"))),
            }
        }
        // A head can be another preset, before or after this one.
        for i in 0..self.presets.len() {
            let head = &self.presets[i].block.head;
            let (text, at) = (self.presets[i].block.head_text(), head[0].span.start);
            if head.len() > 1 {
                let m = format!("a preset head must be a single root, extension, or record name; '{text}' is a trait intersection");
                out.push(doc.error(at, m, ""));
            } else if let [id, ref more @ ..] = heads(s, &text)[..] {
                if !more.is_empty() {
                    out.push(doc.error(at, format!("ambiguous target '{text}' in a preset; it matches several blocks of that name"), "write the name of the type, not of its block"));
                    continue;
                }
                if s.scopes[id].kind == ScopeKind::Trait {
                    let m = format!("a preset head must name a root, extension, or record; '{text}' is a trait");
                    out.push(doc.error(at, m, "a rule about a trait belongs in 'defaults'"));
                } else {
                    self.presets[i].target = Some(id);
                }
            } else if let Some(b) = self.presets.iter().position(|p| p.name == text) {
                self.presets[i].base = Some(b);
            } else {
                let names = s.scopes.iter().filter(|s| s.kind != ScopeKind::Trait).flat_map(|s| [&*s.name, &*s.block]);
                let names = names.chain(self.presets.iter().map(|p| p.name));
                out.push(doc.error(at, format!("unknown target '{text}' in a defaults rule{}", mean(&text, names)), ""));
            }
        }
        self.cycles(doc, out);
        for i in 0..self.presets.len() {
            let mut b = i;
            while let (None, Some(next)) = (self.presets[b].target, self.presets[b].base) {
                b = next;
            }
            self.presets[i].target = self.presets[b].target;
        }
    }

    /// Reports presets that lead back to themselves, as a base or from inside, and makes them unusable.
    fn cycles(&mut self, doc: &Document, out: &mut Vec<Diag>) {
        fn uses(v: &Block, rules: &Rules, out: &mut Vec<usize>) {
            fn value(v: &Value, rules: &Rules, out: &mut Vec<usize>) {
                match &v.kind {
                    Kind::Block(b) => {
                        out.extend(rules.preset(&b.head_text()));
                        uses(b, rules, out)
                    }
                    Kind::List(l) => l.iter().for_each(|v| value(v, rules, out)),
                    Kind::Map(m) => m.iter().for_each(|e| value(&e.value, rules, out)),
                    _ => {}
                }
            }
            for p in &v.props {
                if matches!(p.value.kind, Kind::Block(_)) {
                    out.extend(rules.preset(&p.name.text));
                }
                value(&p.value, rules, out);
            }
        }
        let edges: Vec<Vec<usize>> = self
            .presets
            .iter()
            .map(|p| {
                let mut to: Vec<usize> = p.base.into_iter().collect();
                uses(p.block, self, &mut to);
                to
            })
            .collect();
        // 0 not seen, 1 on the path, 2 done.
        let mut state = vec![0u8; edges.len()];
        fn walk(i: usize, edges: &[Vec<usize>], state: &mut [u8], path: &mut Vec<usize>, found: &mut Vec<Vec<usize>>) {
            state[i] = 1;
            path.push(i);
            for &n in &edges[i] {
                match state[n] {
                    0 => walk(n, edges, state, path, found),
                    1 => found.push(path[path.iter().position(|p| *p == n).unwrap_or(0)..].to_vec()),
                    _ => {}
                }
            }
            path.pop();
            state[i] = 2;
        }
        let mut found = vec![];
        for i in 0..edges.len() {
            if state[i] == 0 {
                walk(i, &edges, &mut state, &mut vec![], &mut found);
            }
        }
        for c in found {
            let names: Vec<_> = c.iter().chain(&c[..1]).map(|&i| self.presets[i].name).collect();
            out.push(doc.error(self.presets[c[0]].key.start, format!("preset reference cycle: {}", names.join(" → ")), "a preset cannot build on itself"));
            for i in c {
                self.presets[i].base = None;
                self.presets[i].target = None;
            }
        }
    }

    pub fn preset(&self, name: &str) -> Option<usize> {
        self.presets.iter().position(|p| p.name == name)
    }

    /// The bases of a preset and itself, lowest first.
    fn chain(&self, i: usize) -> Vec<usize> {
        let mut chain = vec![i];
        while let Some(b) = self.presets[*chain.last().unwrap()].base {
            chain.push(b);
        }
        chain.reverse();
        chain
    }

    /// What the block of a default or a preset can hold.
    pub(crate) fn scoped(&self, s: &'static Schema, block: &Block) -> Option<Scoped<'static>> {
        if let Some(d) = self.defaults.iter().find(|d| d.block.span == block.span) {
            return Some(match &d.target {
                Target::One(t) => Scoped::of(s, *t),
                Target::Traits(t) => Scoped::traits(s, t),
            });
        }
        self.presets.iter().find(|p| p.block.span == block.span)?.target.map(|t| Scoped::of(s, t))
    }

    /// Who wrote it, for people: `tandoor.xdl's default for Android`.
    pub fn who(&self, s: &Schema, by: By) -> String {
        match by {
            By::Schema => "schema".into(),
            By::File => "file".into(),
            By::Default(i) => format!("default {}", self.head(s, i as usize)),
            By::Preset(i) => format!("preset {}", self.presets[i as usize].name),
        }
    }

    /// What a default is for, as `trait Android` or `root androidLibrary`.
    pub fn head(&self, s: &Schema, i: usize) -> String {
        match &self.defaults[i].target {
            Target::One(t) => format!("{} {}", s.scopes[*t].kind.name(), s.scopes[*t].block),
            Target::Traits(t) => format!("trait {}", t.iter().map(|t| &*s.scopes[*t].name).collect::<Vec<_>>().join(" & ")),
        }
    }
}

/// What a head can mean: a type by its name, or a root or an extension by the name of its block.
fn heads(s: &Schema, name: &str) -> Vec<Id> {
    (0..s.scopes.len()).filter(|&i| *s.scopes[i].name == *name || *s.scopes[i].block == *name).collect()
}

/// A value as Tandoor writes it on one line.
pub fn literal(v: &Value) -> String {
    match &v.kind {
        Kind::Bool(b) => b.to_string(),
        Kind::Int(i) => i.to_string(),
        Kind::Float(f) => f.to_string(),
        Kind::Str(s) => quote(s),
        Kind::Ident(s) => s.to_string(),
        Kind::Sym(s) => format!(":{s}"),
        Kind::List(l) => format!("[{}]", l.iter().map(literal).collect::<Vec<_>>().join(", ")),
        Kind::Map(m) if m.is_empty() => "[:]".into(),
        Kind::Map(m) => {
            let entries: Vec<_> = m.iter().map(|e| format!("{}: {}", literal(&e.key), literal(&e.value))).collect();
            format!("[{}]", entries.join(", "))
        }
        Kind::Block(b) => {
            let props: Vec<_> = b.props.iter().map(|p| format!("{} {}", p.name.text, literal(&p.value))).collect();
            let head = if b.head.is_empty() { String::new() } else { b.head_text() + " " };
            if props.is_empty() { format!("{head}{{}}") } else { format!("{head}{{ {} }}", props.join(", ")) }
        }
    }
}

// Checking one text.

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    File,
    Default,
    Preset,
}

/// What can stand in a block: of one scope, or of everything that carries some traits.
#[derive(Clone)]
pub(crate) struct Scoped<'a> {
    /// `root 'JavaLibrary'`, as errors name it.
    kind: ScopeKind,
    pub id: Option<Id>,
    label: String,
    block: String,
    traits: Vec<Id>,
    pub props: Vec<&'a crate::schema::PropDef>,
    pub exts: Vec<Id>,
    closed: bool,
}

impl<'a> Scoped<'a> {
    pub fn of(s: &'a Schema, id: Id) -> Self {
        let x = &s.scopes[id];
        let mut traits = x.traits.clone();
        if x.kind == ScopeKind::Trait {
            traits.push(id);
        }
        Scoped { kind: x.kind, id: Some(id), label: x.name.to_string(), block: x.block.to_string(), traits, props: x.props.iter().collect(), exts: x.exts.clone(), closed: x.closed }
    }

    fn traits(s: &'a Schema, ids: &[Id]) -> Self {
        let mut all = Scoped::of(s, ids[0]);
        for &id in &ids[1..] {
            let more = Scoped::of(s, id);
            all.id = None;
            all.label = format!("{} & {}", all.label, more.label);
            all.traits.extend(more.traits);
            for p in more.props {
                if !all.props.iter().any(|q| q.name == p.name) {
                    all.props.push(p);
                }
            }
        }
        // What at least one carrier of the traits can have; the others are not reached.
        let carriers = || s.scopes.iter().filter(|c| c.kind != ScopeKind::Trait && all.traits.iter().all(|t| c.traits.contains(t)));
        all.exts = (0..s.scopes.len()).filter(|&e| s.scopes[e].kind == ScopeKind::Extension && (s.applies(e, None, &all.traits) || carriers().any(|c| c.exts.contains(&e)))).collect();
        all
    }
}

struct Check<'a, 'b> {
    s: &'a Schema,
    rules: &'b Rules<'a>,
    doc: &'b Document,
    out: &'b mut Vec<Diag>,
    mode: Mode,
    /// Tandoor's own demands on top of XDL's.
    tandoor: bool,
}

/// Judges a module's file. Gives the root and the preset it starts from, or none when even that is unclear.
pub fn check<'a>(s: &'a Schema, rules: &Rules<'a>, doc: &Document, tandoor: bool, out: &mut Vec<Diag>) -> Option<(Id, Option<usize>)> {
    let Some(block) = doc.blocks.first() else {
        let mut roots: Vec<_> = s.roots().map(|r| format!("`{} {{ }}`", r.block)).collect();
        roots.truncate(4);
        out.push(doc.error(0, "the file is empty", format!("write one block, such as {}", roots.join(", "))));
        return None;
    };
    if let Some(more) = doc.blocks.get(1) {
        let m = format!("multiple top-level bodies are not yet supported; found '{}' and '{}'", block.head_text(), more.head_text());
        out.push(doc.error(more.span.start, m, "a file describes one module"));
    }
    check_block(s, rules, doc, block, tandoor, out)
}

/// Judges one top-level block of `doc` against `s` and `rules`.
pub fn check_block<'a>(s: &'a Schema, rules: &Rules<'a>, doc: &Document, block: &Block, tandoor: bool, out: &mut Vec<Diag>) -> Option<(Id, Option<usize>)> {
    let head = block.head_text();
    let preset = rules.preset(&head);
    let root = match (s.root(&head), preset) {
        (Some(r), _) => r,
        (_, Some(p)) => {
            let target = rules.presets[p].target?;
            if s.scopes[target].kind != ScopeKind::Root {
                out.push(doc.error(block.span.start, misplaced(&head, &s.scopes[target], "a top-level body"), ""));
                return None;
            }
            target
        }
        _ => {
            let names = s.roots().map(|r| &*r.block).chain(rules.presets.iter().map(|p| p.name));
            // A type name where its block name belongs is a common slip, however different the two look.
            let hint = match s.scope(&head) {
                Some(i) if s.scopes[i].kind == ScopeKind::Root => format!("; did you mean '{}'?", s.scopes[i].block),
                _ => mean(&head, names),
            };
            let what = if tandoor { "is not a kind of module or a preset" } else { "is not a valid root" };
            out.push(doc.error(block.span.start, format!("'{head}' {what}{hint}"), ""));
            return None;
        }
    };
    Check { s, rules, doc, out, mode: Mode::File, tandoor }.block(&Scoped::of(s, root), block);
    Some((root, preset))
}

impl<'a> Check<'a, '_> {
    fn error(&mut self, at: Pos, message: impl Into<String>, hint: impl Into<String>) {
        self.out.push(self.doc.error(at, message, hint));
    }

    fn block(&mut self, scope: &Scoped<'a>, b: &Block) {
        let mut seen: Vec<&str> = vec![];
        let mut on: Vec<(Id, &str, bool)> = vec![];
        let mut presets: Vec<(usize, &crate::syntax::Prop)> = vec![];
        for p in &b.props {
            let (name, at) = (&*p.name.text, p.name.span.start);
            if let Some(d) = scope.props.iter().find(|d| *d.name == *name) {
                if seen.contains(&name) {
                    self.error(at, format!("property '{name}' is assigned more than once"), "keep one of them");
                }
                seen.push(name);
                if holds_rules(&d.ty) {
                    self.rule_slot(name, at, &d.ty, &p.value);
                    continue;
                }
                self.value(&d.ty, &p.value);
                continue;
            }
            if let Some(&e) = scope.exts.iter().find(|&&e| *self.s.scopes[e].block == *name) {
                self.extension(e, name, at, &p.value, &mut on, false);
                continue;
            }
            match self.rules.preset(name) {
                Some(i) => presets.push((i, p)),
                None => self.unknown(scope, name, at),
            }
        }
        // Last, so that an extension switched on twice is reported at the preset, wherever that stands.
        for (i, p) in presets {
            self.preset_block(scope, i, &p.name.text, p.name.span.start, &p.value, &mut on);
        }
    }

    /// `defaults` and `presets`; [`Rules`] checks what is in them.
    fn rule_slot(&mut self, name: &str, at: Pos, ty: &Ty, v: &Value) {
        let what = if matches!(ty, Ty::List(_)) { "list" } else { "map" };
        match (ty, &v.kind) {
            _ if self.mode != Mode::File => {
                let m = format!("a defaults rule may not assign '{}'-typed property '{name}' (no defaults-about-defaults)", self.s.ty_name(ty));
                self.error(at, m, "")
            }
            (Ty::List(_), Kind::List(_)) | (Ty::Map(..), Kind::Map(_)) => {}
            (_, Kind::Block(b)) if b.head.is_empty() => {
                self.error(v.span.start, format!("'{name}' is a rule {what} and has no composition ops; write the rules directly"), "")
            }
            (_, Kind::List(l)) if l.is_empty() => {
                self.error(v.span.start, format!("type mismatch: expected {}, got list", self.s.ty_name(ty)), "the empty map is `[:]`")
            }
            _ => self.error(v.span.start, format!("type mismatch: expected {}, got {}", self.s.ty_name(ty), v.kind_name()), ""),
        }
    }

    fn extension<'n>(&mut self, e: Id, name: &'n str, at: Pos, v: &Value, on: &mut Vec<(Id, &'n str, bool)>, preset: bool) {
        if let Some(&(_, other, by_preset)) = on.iter().find(|o| o.0 == e) {
            let block = &self.s.scopes[e].block;
            let m = match (preset, by_preset) {
                (true, true) if name == other => format!("preset '{name}' is invoked more than once"),
                (true, true) => format!("preset '{name}' activates extension '{block}', which is already activated by preset '{other}'"),
                (true, false) => format!("preset '{name}' activates extension '{block}', which is already activated directly"),
                _ => format!("extension '{block}' is activated more than once"),
            };
            self.error(at, m, "put both into one block");
        }
        on.push((e, name, preset));
        match &v.kind {
            Kind::Block(b) if b.head.is_empty() => self.block(&Scoped::of(self.s, e), b),
            _ => {
                let what = if preset { "preset" } else { "extension" };
                self.error(v.span.start, format!("{what} '{name}' must be activated with a '{{ ... }}' block"), format!("write `{name} {{}}`"))
            }
        }
    }

    fn preset_block<'n>(&mut self, scope: &Scoped<'a>, i: usize, name: &'n str, at: Pos, v: &Value, on: &mut Vec<(Id, &'n str, bool)>) {
        if self.mode == Mode::Default {
            let m = format!("preset '{name}' cannot be invoked in a defaults rule; presets can only be referenced from other presets");
            return self.error(at, m, "write its settings here, or make this rule a preset");
        }
        let Some(target) = self.rules.presets[i].target else { return };
        let t = &self.s.scopes[target];
        if t.kind != ScopeKind::Extension {
            return self.error(at, misplaced(name, t, "an extension activation"), "");
        }
        if !scope.exts.contains(&target) {
            let why = self.why_not(scope, target);
            return self.error(at, format!("preset '{name}' activates extension '{}', which {why}", t.name), "");
        }
        self.extension(target, name, at, v, on, true);
    }

    fn unknown(&mut self, scope: &Scoped<'a>, name: &str, at: Pos) {
        let s = self.s;
        // Known, but not here: say where it belongs.
        if let Some(e) = s.scopes.iter().position(|x| x.kind == ScopeKind::Extension && *x.block == *name) {
            let x = &s.scopes[e];
            let lead = if self.mode == Mode::File { format!("unknown property '{name}'; ") } else { String::new() };
            let roots: Vec<_> = s.roots().filter(|r| r.exts.iter().any(|&e| *s.scopes[e].block == *name)).map(|r| format!("'{}'", r.block)).collect();
            let hint = if self.tandoor && !roots.is_empty() { format!("'{name}' is for {}", roots.join(", ")) } else { String::new() };
            return self.error(at, format!("{lead}extension '{}' {}", x.name, self.why_not(scope, e)), hint);
        }
        let presets = self.rules.presets.iter().filter(|p| p.target.is_some_and(|t| scope.exts.contains(&t))).map(|p| p.name);
        let names = scope.props.iter().map(|p| &*p.name).chain(scope.exts.iter().map(|&e| &*s.scopes[e].block));
        let near = mean(name, names.chain(presets));
        let m = match (self.mode, scope.kind) {
            (Mode::File, _) | (_, ScopeKind::Record) => format!("unknown property '{name}'{near}"),
            (_, k) => format!("property '{name}' is not declared on {} '{}'{near}", k.name(), scope.block),
        };
        // The same name in a neighbour, for example Module's in a block about Android.
        let hint = if self.tandoor && near.is_empty() && matches!(scope.kind, ScopeKind::Trait | ScopeKind::Root) {
            let of = |k: ScopeKind| -> Vec<String> { s.scopes.iter().filter(|x| x.kind == k && *x.block != *scope.block && x.props.iter().any(|p| *p.name == *name)).map(|x| format!("'{}'", x.block)).collect() };
            let mut l = of(ScopeKind::Trait); if l.is_empty() { l = of(ScopeKind::Root); }
            if l.is_empty() { String::new() } else { format!("'{name}' belongs in {}", l.join(" or ")) }
        } else { String::new() };
        self.error(at, m, hint);
    }

    /// Why an extension cannot stand in a scope.
    fn why_not(&self, scope: &Scoped<'a>, e: Id) -> String {
        let s = self.s;
        let x = &s.scopes[e];
        let here = format!("{} '{}'", scope.kind.name(), scope.label);
        if scope.closed {
            return format!("cannot be activated on closed {here}");
        }
        let lacks: Vec<_> = x.needs.iter().filter(|t| !scope.traits.contains(t)).map(|t| format!("'{}'", s.scopes[*t].name)).collect();
        if x.bodies.is_empty() || scope.id.is_some_and(|i| x.bodies.contains(&i)) {
            return format!("requires trait {}, but {here} does not declare it", lacks.join(", "));
        }
        let mut by_kind: Vec<(ScopeKind, Vec<String>)> = vec![];
        for b in &x.bodies {
            let b = &s.scopes[*b];
            match by_kind.iter_mut().find(|k| k.0 == b.kind) {
                Some(k) => k.1.push(format!("'{}'", b.name)),
                None => by_kind.push((b.kind, vec![format!("'{}'", b.name)])),
            }
        }
        let list: Vec<_> = by_kind.iter().map(|(k, n)| format!("{} {}", k.name(), n.join(", "))).collect();
        let needs = if lacks.is_empty() { String::new() } else { format!(" and requires trait {}", lacks.join(", ")) };
        format!("is only applicable to {}{needs}", list.join(" and "))
    }

    fn mismatch(&mut self, ty: &Ty, v: &Value) {
        let wanted = match ty {
            Ty::Alias(i) => match &self.s.aliases[*i].body {
                Body::Refined(p, _) => p.name().to_string(),
                _ => self.s.ty_name(ty),
            },
            _ => self.s.ty_name(ty),
        };
        let hint = match (ty, &v.kind) {
            (Ty::List(_), Kind::Sym(_) | Kind::Str(_)) => format!("write [{}]", literal(v)),
            (Ty::Prim(Prim::Str), Kind::Sym(s)) => format!("write {}", quote(s)),
            (Ty::Prim(Prim::Sym), Kind::Str(t)) => format!("write :{t}"),
            (Ty::Prim(Prim::Str), Kind::Int(_) | Kind::Float(_)) => format!("write \"{}\"", literal(v)),
            (Ty::Scope(_), _) => "write `{ ... }`".into(),
            _ => String::new(),
        };
        self.error(v.span.start, format!("type mismatch: expected {wanted}, got {}", v.kind_name()), hint);
    }

    fn value(&mut self, ty: &'a Ty, v: &Value) {
        match ty {
            Ty::Prim(p) => {
                if !p.takes(v) {
                    self.mismatch(ty, v)
                }
            }
            Ty::Rule => {}
            Ty::Alias(i) => match &self.s.aliases[*i].body {
                Body::Refined(p, _) if !p.takes(v) => self.mismatch(ty, v),
                Body::Refined(_, pred) if !pred.holds(v) => {
                    let near = match pred {
                        Pred::In(set) => mean(&literal(v), set.iter().map(literal)),
                        Pred::Range(lo, hi) => match v.kind {
                            Kind::Int(i) => format!("; did you mean '{}'?", (i as f64).clamp(*lo, *hi)),
                            _ => String::new(),
                        },
                        _ => String::new(),
                    };
                    let m = format!("value does not satisfy refinement '{}': expected {}{near}", self.s.aliases[*i].name, Schema::pred_text(pred));
                    self.error(v.span.start, m, "");
                }
                Body::Union(_) => match branch(self.s, self.rules, ty, v) {
                    Ok(b) => match &v.kind {
                        Kind::Block(block) if matches!(b, Ty::Scope(_)) => self.record(b, block),
                        _ => self.value(b, v),
                    },
                    Err(m) => {
                        let hint = match (&v.kind, m.starts_with("value does not structurally")) {
                            (Kind::Block(_), true) => self.shapes(ty),
                            _ => String::new(),
                        };
                        self.error(v.span.start, m, hint)
                    }
                },
                _ => {}
            },
            Ty::Scope(id) => match &v.kind {
                Kind::Block(b) if b.head.is_empty() => self.record(ty, b),
                Kind::Block(b) => {
                    let name = b.head_text();
                    let (t, at) = (&self.s.scopes[*id], v.span.start);
                    match self.rules.preset(&name) {
                        Some(_) if self.mode == Mode::Default => {
                            let m = format!("preset '{name}' cannot be invoked in a defaults rule; presets can only be referenced from other presets");
                            self.error(at, m, "")
                        }
                        Some(p) => match self.rules.presets[p].target {
                            Some(target) if target == *id => self.record(ty, b),
                            Some(target) => {
                                let m = misplaced(&name, &self.s.scopes[target], &format!("a {}-typed value", t.name));
                                self.error(at, m, "")
                            }
                            None => {}
                        },
                        None => self.error(at, format!("expected {}; got '{name} {{...}}'", t.name), "write `{ ... }` without the name"),
                    }
                }
                _ => self.mismatch(ty, v),
            },
            Ty::List(e) => match &v.kind {
                Kind::List(l) => {
                    if self.tandoor && self.mode != Mode::File && matches!(self.s.ty_name(e).as_str(), "Dependency" | "TestDependency") {
                        let m = "a plain list of dependencies in defaults or presets would replace the list of a lower rule and be replaced by a higher one";
                        self.error(v.span.start, m, "write `{ append [...] }`, which adds to them");
                    }
                    l.iter().for_each(|v| self.value(e, v))
                }
                Kind::Block(b) if b.head.is_empty() => self.ops(ty, b),
                _ => self.mismatch(ty, v),
            },
            Ty::Map(k, e) => match &v.kind {
                Kind::Map(m) => {
                    if self.tandoor && self.mode != Mode::File && matches!(**e, Ty::Scope(_)) {
                        let m = "a plain map of blocks in defaults or presets would replace the map of a lower rule and be replaced by a higher one";
                        self.error(v.span.start, m, "write `{ put [...] }`, which adds to it");
                    }
                    self.entries(k, e, m)
                }
                Kind::Block(b) if b.head.is_empty() => self.ops(ty, b),
                // `[]` is an empty list; the hint is worth its own words.
                Kind::List(l) if l.is_empty() => self.error(v.span.start, format!("type mismatch: expected {}, got list", self.s.ty_name(ty)), "the empty map is `[:]`"),
                _ => self.mismatch(ty, v),
            },
        }
    }

    /// The records a union takes, by the properties that tell them apart.
    fn shapes(&self, ty: &Ty) -> String {
        let shapes: Vec<String> = self
            .s
            .union(ty)
            .into_iter()
            .flatten()
            .filter_map(|(t, _)| match t {
                Ty::Scope(i) => Some(&self.s.scopes[*i]),
                _ => None,
            })
            .map(|r| format!("{{ {} }}", r.props.iter().map(|p| if p.optional || p.default.is_some() { format!("{}?", p.name) } else { p.name.to_string() }).collect::<Vec<_>>().join(", ")))
            .collect();
        if shapes.is_empty() { String::new() } else { format!("it takes {}", shapes.join(" or ")) }
    }

    fn record(&mut self, ty: &'a Ty, b: &Block) {
        if let Ty::Scope(id) = ty {
            self.block(&Scoped::of(self.s, *id), b)
        }
    }

    fn entries(&mut self, k: &'a Ty, e: &'a Ty, m: &[Entry]) {
        for (i, x) in m.iter().enumerate() {
            match (&x.key.kind, k) {
                (Kind::Ident(name), Ty::Prim(p)) if *p != Prim::Str => {
                    let hint = if *p == Prim::Sym { format!(" (try ':{name}')") } else { String::new() };
                    let m = format!("map key '{name}' is an identifier; this map expects {} keys{hint}", p.name());
                    self.error(x.key.span.start, m, "");
                }
                _ => self.value(k, &x.key),
            }
            if m[..i].iter().any(|y| y.key.same(&x.key)) {
                self.error(x.key.span.start, format!("duplicate map key {}", key_text(&x.key)), "keep one of them");
            }
            self.value(e, &x.value);
        }
    }

    /// `{ append [...] }` and its relatives, where a list or a map stands.
    fn ops(&mut self, ty: &'a Ty, b: &Block) {
        let list = matches!(ty, Ty::List(_));
        let known: &[&str] = if list { &["seed", "prepend", "append", "remove", "reset"] } else { &["seed", "put", "remove", "reset"] };
        if b.props.is_empty() {
            let m = format!("empty '{{ }}' is not a valid op record for '{}'; specify at least one of {{{}}}", self.s.ty_name(ty), known.join(", "));
            return self.error(b.span.start, m, if list { "the empty list is `[]`" } else { "the empty map is `[:]`" });
        }
        let floor: Vec<_> = b.props.iter().filter(|p| matches!(&*p.name.text, "seed" | "reset")).collect();
        if let [first, second, ..] = floor[..] {
            let m = format!("'seed' / 'reset' all set the value — choose one; '{}' already does", first.name.text);
            self.error(second.name.span.start, m, "keep one of them");
        }
        if let (Some(whole), Some(put)) = (floor.first(), b.get("put")) {
            if let (Kind::Map(a), Kind::Map(b)) = (&whole.value.kind, &put.value.kind) {
                for x in b.iter().filter(|x| a.iter().any(|y| y.key.same(&x.key))) {
                    let m = format!("key {} is set by both '{}' and 'put' in one block — a key may appear in only one of them", key_text(&x.key), whole.name.text);
                    self.error(x.key.span.start, m, "keep one of them");
                }
            }
        }
        for p in &b.props {
            let (op, at) = (&*p.name.text, p.name.span.start);
            if !known.contains(&op) {
                let (hint, note) = match op {
                    "restrict" | "sort" => (String::new(), format!("'{op}' is outside Tandoor's subset")),
                    "append" | "prepend" if !list => ("; did you mean 'put'?".into(), String::new()),
                    "put" if list => ("; did you mean one of 'append', 'prepend'?".into(), String::new()),
                    _ => (mean(op, known), String::new()),
                };
                let m = format!("unknown op '{op}' for '{}'; expected one of {{{}}}{hint}", self.s.ty_name(ty), known.join(", "));
                self.error(at, m, note);
                continue;
            }
            match (ty, &p.value.kind) {
                (Ty::List(e), Kind::List(l)) => l.iter().for_each(|v| self.value(e, v)),
                (Ty::Map(k, _), Kind::List(l)) if op == "remove" => l.iter().for_each(|v| self.value(k, v)),
                (Ty::Map(k, e), Kind::Map(m)) if op != "remove" => self.entries(k, e, m),
                _ => {
                    let want = match ty {
                        Ty::Map(k, _) if op == "remove" => format!("a list of {} keys", self.s.ty_name(k)),
                        Ty::Map(..) => format!("a {} map literal", self.s.ty_name(ty)),
                        _ => format!("a {} list literal", self.s.ty_name(ty)),
                    };
                    let hint = if op == "remove" && !list { "name the keys: `remove [\"a\", \"b\"]`" } else { "" };
                    self.error(p.value.span.start, format!("op '{op}' expects {want}, got {}", p.value.kind_name()), hint);
                }
            }
        }
    }
}

/// A preset where its kind of block cannot stand.
fn misplaced(name: &str, t: &crate::schema::Scope, place: &str) -> String {
    let fits = match t.kind {
        ScopeKind::Root => "the top-level body".into(),
        ScopeKind::Extension => "an activation position inside a carrier the extension applies to".into(),
        _ => format!("a {}-typed property", t.name),
    };
    format!("preset '{name}' targets {} '{}' — usable at {fits}, not as {place}", t.kind.name(), t.name)
}

/// A key as errors show it: text always in quotes.
fn key_text(k: &Value) -> String {
    match &k.kind {
        Kind::Ident(s) => quote(s),
        Kind::Float(f) => f.parse::<f64>().map_or(f.to_string(), |f| format!("{f:?}")),
        _ => literal(k),
    }
}

/// The branch of a union that a value takes: by its kind, and for a block by its name or its properties.
fn branch<'a>(s: &'a Schema, rules: &Rules, ty: &'a Ty, v: &Value) -> Result<&'a Ty, String> {
    let all = s.union(ty).unwrap_or(&[]);
    let names = || all.iter().map(|(t, _)| s.ty_name(t)).collect::<Vec<_>>().join(", ");
    let records = || all.iter().filter_map(|(t, _)| if let Ty::Scope(i) = t { Some((t, &s.scopes[*i])) } else { None });
    if let Kind::Block(b) = &v.kind {
        if !b.head.is_empty() {
            let head = b.head_text();
            if let Some((t, _)) = records().find(|(_, r)| *r.name == *head) {
                return Ok(t);
            }
            if let Some(id) = rules.preset(&head).and_then(|p| rules.presets[p].target) {
                let t = &s.scopes[id];
                return records()
                    .find(|(b, _)| **b == Ty::Scope(id))
                    .map(|b| b.0)
                    .ok_or_else(|| misplaced(&head, t, &format!("a branch of union [{}]", names())));
            }
            let presets = rules.presets.iter().filter(|p| p.target.is_some_and(|t| records().any(|r| *r.0 == Ty::Scope(t))));
            return Err(format!("'{head}' is not a valid branch of union [{}]{}", names(), mean(&head, presets.map(|p| p.name))));
        }
        let mut open: Vec<_> = records().collect();
        match open.len() {
            0 => return Err(format!("value of type record does not match union [{}]", names())),
            1 => return Ok(open[0].0),
            _ => {}
        }
        // Every written name must be known; then the branch with the most of its required properties written.
        let known = |r: &crate::schema::Scope, n: &str| r.props.iter().any(|p| *p.name == *n) || r.exts.iter().any(|&e| *s.scopes[e].block == *n);
        open.retain(|(_, r)| b.props.iter().all(|p| known(r, &p.name.text)));
        let score = |r: &crate::schema::Scope| r.props.iter().filter(|p| !p.optional && p.default.is_none() && b.get(&p.name).is_some()).count();
        let best = open.iter().map(|(_, r)| score(r)).max();
        let Some(best) = best else {
            return Err(format!("value does not structurally match any branch of union [{}]", names()));
        };
        open.retain(|(_, r)| score(r) == best);
        return match open[..] {
            [(t, _)] => Ok(t),
            _ => {
                let names: Vec<_> = open.iter().map(|(_, r)| &*r.name).collect();
                Err(format!("ambiguous record value matches branches [{}]; clarify with 'BranchName {{ ... }}'", names.join(", ")))
            }
        };
    }
    let fits = |t: &Ty| match (t, &v.kind) {
        (Ty::Prim(p), _) => p.takes(v),
        (Ty::List(_), Kind::List(_)) | (Ty::Map(..), Kind::Map(_)) => true,
        (Ty::Alias(i), _) => matches!(&s.aliases[*i].body, Body::Refined(p, pred) if p.takes(v) && pred.holds(v)),
        _ => false,
    };
    all.iter()
        .find(|(t, _)| fits(t))
        .map(|(t, _)| t)
        .ok_or_else(|| format!("value of type {} does not match union [{}]", v.kind_name(), names()))
}

// Combining.

/// A block that contributes to a scope. Higher levels win; equal levels must agree.
#[derive(Clone, Copy)]
struct Part<'a> {
    block: &'a Block,
    by: By,
    level: u32,
}

/// A value that contributes to a property.
#[derive(Clone, Copy)]
struct Given<'a> {
    v: &'a Value,
    by: By,
    level: u32,
}

/// A block written for a scope: its level, who wrote it, and the preset it was written with.
type Use<'a> = (u32, By, &'a Block, Option<usize>);

/// Defaults of one scope take the levels 0 to 3, so what comes from outside starts above.
const ABOVE: u32 = 4;

pub struct Merge<'a, 'r> {
    s: &'a Schema,
    rules: &'r Rules<'a>,
    doc: &'r Document,
    pub errors: Vec<Diag>,
    /// The blocks of defaults that alone switched on the blocks we are in. None does so again inside itself, or a rule
    /// such as `E { e { } }` would never end.
    brought: Vec<Pos>,
}

impl<'a, 'r> Merge<'a, 'r> {
    pub fn new(s: &'a Schema, rules: &'r Rules<'a>, doc: &'r Document) -> Self {
        Merge { s, rules, doc, errors: vec![], brought: vec![] }
    }

    /// The values in effect of a file that [`check`] has accepted (or judged: what is ill-typed is left out here).
    pub fn root(&mut self, root: Id, preset: Option<usize>, block: &'a Block) -> Rec<'a> {
        let mut parts = vec![];
        self.layer(&[(0, By::File, block, preset)], &mut parts);
        self.scope(root, &parts, block.span.start)
    }

    /// Lines up the blocks that make up one scope: of equal rank first what their presets bring, then what is written.
    fn layer(&self, uses: &[Use<'a>], out: &mut Vec<Part<'a>>) {
        let mut level = ABOVE;
        let mut i = 0;
        while i < uses.len() {
            let same = uses[i..].iter().take_while(|u| u.0 == uses[i].0).count();
            let group = &uses[i..i + same];
            let chains: Vec<Vec<usize>> = group.iter().map(|u| u.3.map_or(vec![], |p| self.rules.chain(p))).collect();
            let deepest = chains.iter().map(Vec::len).max().unwrap_or(0) as u32;
            let from = out.len();
            for c in &chains {
                // Written again, a preset stays at its lowest place, so that what was written over it there still counts.
                if out[..from].iter().any(|o| c.last().is_some_and(|&p| o.by == By::Preset(p as u16) && std::ptr::eq(o.block, self.rules.presets[p].block))) {
                    continue;
                }
                for (n, &p) in c.iter().enumerate() {
                    let level = level + deepest - c.len() as u32 + n as u32;
                    out.push(Part { block: self.rules.presets[p].block, by: By::Preset(p as u16), level });
                }
            }
            out[from..].sort_by_key(|p| p.level);
            out.extend(group.iter().map(|u| Part { block: u.2, by: u.1, level: level + deepest }));
            level += deepest + 1;
            i += same;
        }
    }

    /// A block inside another one, unless only defaults ask for it, and the same ones that brought a block around it.
    fn inside(&mut self, id: Id, uses: &[Use<'a>], site: Pos) -> Option<Rec<'a>> {
        let mut by = vec![];
        if uses.iter().all(|u| matches!(u.1, By::Default(_))) {
            by.extend(uses.iter().map(|u| u.2.open));
            if by.iter().all(|b| self.brought.contains(b)) {
                return None;
            }
        }
        let mut parts = vec![];
        self.layer(uses, &mut parts);
        let before = self.brought.len();
        self.brought.extend(by);
        let rec = self.scope(id, &parts, site);
        self.brought.truncate(before);
        Some(rec)
    }

    fn scope(&mut self, id: Id, parts: &[Part<'a>], site: Pos) -> Rec<'a> {
        let s = self.s;
        let scope = &s.scopes[id];
        // The nearest place in the module's own file, where a missing value is to be written.
        let written = parts.iter().rev().find(|p| p.by == By::File);
        let site = written.map_or(site, |p| p.block.span.start);
        let top = parts.last().map_or(Origin { by: By::File, pos: site }, |p| Origin { by: p.by, pos: p.block.span.start });
        let about = &self.rules.by_scope[id];
        let mut all: Vec<Part<'a>> = Vec::with_capacity(about.len() + parts.len());
        all.extend(about.iter().map(|&(rank, i)| Part { block: self.rules.defaults[i as usize].block, by: By::Default(i), level: rank }));
        all.extend_from_slice(parts);

        let mut given: Vec<Vec<Given<'a>>> = vec![vec![]; scope.props.len()];
        let mut on: Vec<(Id, Vec<Use<'a>>)> = vec![];
        for part in &all {
            for p in &part.block.props {
                let name = &*p.name.text;
                if let Some(i) = scope.props.iter().position(|d| *d.name == *name) {
                    // The first of two in one block; the check has reported the second.
                    if given[i].last().is_none_or(|g| g.level != part.level || g.by != part.by) {
                        given[i].push(Given { v: &p.value, by: part.by, level: part.level });
                    }
                    continue;
                }
                let Kind::Block(b) = &p.value.kind else { continue };
                let (ext, preset) = match scope.exts.iter().find(|&&e| *s.scopes[e].block == *name) {
                    Some(&e) => (e, None),
                    None => match self.rules.preset(name).map(|i| (self.rules.presets[i].target, i)) {
                        Some((Some(t), i)) if scope.exts.contains(&t) && !matches!(part.by, By::Default(_)) => (t, Some(i)),
                        _ => continue,
                    },
                };
                let x = match on.iter().position(|o| o.0 == ext) {
                    Some(x) => x,
                    None => {
                        on.push((ext, vec![]));
                        on.len() - 1
                    }
                };
                if !on[x].1.iter().any(|u| u.0 == part.level && u.1 == By::File && part.by == By::File) {
                    on[x].1.push((part.level, part.by, b, preset));
                }
            }
        }

        let mut props = Vec::with_capacity(scope.props.len());
        for (i, d) in scope.props.iter().enumerate() {
            let owner = if matches!(scope.kind, ScopeKind::Root | ScopeKind::Extension) { &scope.block } else { &scope.name };
            if let Some(item) = self.prop(d, owner, &given[i], site) {
                props.push((i, item));
            }
        }
        let mut exts = vec![];
        for &e in &scope.exts {
            if let Some((_, uses)) = on.iter().find(|o| o.0 == e) {
                exts.extend(self.inside(e, uses, site));
            }
        }
        Rec { scope: id, props, exts, at: top }
    }

    fn prop(&mut self, d: &'a crate::schema::PropDef, owner: &str, given: &[Given<'a>], site: Pos) -> Option<Item<'a>> {
        let cell = Cell { name: &d.name, owner, site };
        let low = d.default.as_ref().map(|v| Given { v, by: By::Schema, level: 0 });
        if given.is_empty() {
            if low.is_none() && !d.optional && !holds_rules(&d.ty) {
                let m = format!("missing required property '{}' on '{owner}'", d.name);
                let example = match (&d.ty, &d.default) {
                    (Ty::Prim(Prim::Str), _) => format!("write `{} \"...\"`", d.name),
                    _ => format!("write `{} ...` ({})", d.name, self.s.ty_name(&d.ty)),
                };
                self.errors.push(self.doc.error(site, m, example));
            }
            return self.fold(&d.ty, &[low?], cell);
        }
        // Only a list or a map can add to what the schema starts with.
        if let (Some(low), Ty::List(_) | Ty::Map(..)) = (low, &d.ty) {
            let mut all = vec![low];
            all.extend(given.iter().map(|g| Given { level: g.level + 1, ..*g }));
            return self.fold(&d.ty, &all, cell);
        }
        self.fold(&d.ty, given, cell)
    }

    /// One value out of all that is given for it, lowest first.
    fn fold(&mut self, ty: &'a Ty, given: &[Given<'a>], cell: Cell) -> Option<Item<'a>> {
        let top = *given.last()?;
        let at = Origin { by: top.by, pos: top.v.span.start };
        match ty {
            Ty::Rule => None,
            Ty::Prim(p) => {
                if !p.takes(top.v) {
                    return None;
                }
                self.agree(given, &cell, true)?;
                Some(Item { val: Val::One(top.v), ty, at })
            }
            Ty::Alias(i) => match &self.s.aliases[*i].body {
                Body::Refined(p, pred) => {
                    if !p.takes(top.v) || !pred.holds(top.v) {
                        return None;
                    }
                    self.agree(given, &cell, true)?;
                    Some(Item { val: Val::One(top.v), ty, at })
                }
                _ => {
                    let took = |g: &Given<'a>| branch(self.s, self.rules, ty, g.v).ok();
                    let mine = took(&top)?;
                    // What another branch gave is not a lower layer of this one, and hides what lies below it.
                    let from = given.iter().rposition(|g| took(g) != Some(mine)).map_or(0, |i| i + 1);
                    if from > 0 && given[from - 1].level == top.level {
                        let other = given[from - 1];
                        let shown = |t: Option<&Ty>| t.map_or(String::new(), |t| format!(" = branch {}", self.s.ty_name(t)));
                        let names = [(other, shown(took(&other))), (top, shown(Some(mine)))];
                        self.conflict(&cell, &names, "");
                        return None;
                    }
                    self.fold(mine, &given[from..], cell)
                }
            },
            Ty::Scope(id) => {
                let mut uses = vec![];
                for g in given {
                    if let Kind::Block(b) = &g.v.kind {
                        let head = b.head_text();
                        // One that builds on itself has no target; following it would never end.
                        let preset = if head.is_empty() { None } else { self.rules.preset(&head) }.filter(|&p| self.rules.presets[p].target.is_some());
                        uses.push((g.level, g.by, b, preset));
                    }
                }
                if !matches!(top.v.kind, Kind::Block(_)) {
                    return None;
                }
                Some(Item { val: Val::Rec(self.inside(*id, &uses, cell.site)?), ty, at })
            }
            Ty::List(e) if **e == Ty::Rule => Some(Item { val: Val::Rules, ty, at }),
            Ty::Map(_, e) if **e == Ty::Rule => Some(Item { val: Val::Rules, ty, at }),
            Ty::List(e) => self.fold_list(ty, e, given, cell),
            Ty::Map(_, e) => self.fold_map(ty, e, given, cell),
        }
    }

    /// Values of the highest rank must be the same.
    fn agree(&mut self, given: &[Given<'a>], cell: &Cell, show: bool) -> Option<()> {
        let top = given.last()?;
        let other = given.iter().rev().skip(1).take_while(|g| g.level == top.level).find(|g| !g.v.same(top.v));
        let Some(other) = other else { return Some(()) };
        let shown = |g: &Given| if show { format!(" = {}", literal(g.v)) } else { String::new() };
        let names = [(*other, shown(other)), (*top, shown(top))];
        self.conflict(cell, &names, "");
        None
    }

    fn conflict(&mut self, cell: &Cell, who: &[(Given<'a>, String); 2], more: &str) {
        let name = |g: &Given| match g.by {
            By::Default(i) => self.rules.head(self.s, i as usize),
            by => self.rules.who(self.s, by).replace("preset ", "preset '") + if matches!(by, By::Preset(_)) { "'" } else { "" },
        };
        let m = format!(
            "conflicting defaults for property '{}' on '{}': {}{} and {}{} (defined at the same specificity{more}); set it explicitly to resolve the conflict",
            cell.name,
            cell.owner,
            name(&who[0].0),
            who[0].1,
            name(&who[1].0),
            who[1].1,
        );
        let place = |g: &Given| self.rules.doc.map_or(String::new(), |d| format!("{}:{}", d.file, d.at(g.v.span.start).0));
        let hint = format!("they are at {} and {}; put both into one rule, or set it in this file", place(&who[0].0), place(&who[1].0));
        self.errors.push(self.doc.error(cell.site, m, hint));
    }

    fn fold_list(&mut self, ty: &'a Ty, e: &'a Ty, given: &[Given<'a>], cell: Cell) -> Option<Item<'a>> {
        let top = given.last()?;
        let mut mixed = false;
        type Part<'a> = Vec<(&'a Value, By, u32)>;
        let (mut pre, mut seed, mut post): (Part, Part, Part) = (vec![], vec![], vec![]);
        let mut seeded: Option<Given<'a>> = None;
        let mut seen: [Option<Given<'a>>; 2] = [None, None];
        // Of two that do not agree, and whether a higher plain list settles it; a higher `reset` always does.
        let mut open: Option<([Given<'a>; 2], bool)> = None;
        for (n, g) in given.iter().enumerate() {
            let ops = ops(g.v)?;
            // The base of two presets adds its elements once.
            if given[..n].iter().any(|o| std::ptr::eq(o.v, g.v)) {
                continue;
            }
            // Equal ranks may add at opposite ends, but not both at one end, nor both set the whole.
            let reset = find(&ops, "reset");
            let whole = reset.or(find(&ops, "seed"));
            if let Some(new) = whole {
                match seeded.filter(|o| o.level == g.level) {
                    Some(old) if !new.same(old.v) => open = Some(([old, *g], true)),
                    _ if reset.is_some() || open.is_some_and(|o| o.1) => open = None,
                    _ => {}
                }
            }
            let mut skip = [false; 2];
            for (i, op) in ["prepend", "append"].into_iter().enumerate() {
                let Some(new) = find(&ops, op).filter(|v| !is_empty(v)) else { continue };
                if let Some(old) = seen[i].filter(|o| o.level == g.level) {
                    if !new.same(old.v) {
                        open = Some(([old, *g], false));
                    }
                    skip[i] = true;
                }
                seen[i] = Some(Given { v: new, ..*g });
            }
            if find(&ops, "reset").is_some() {
                (pre, seed, post) = (vec![], vec![], vec![]);
            }
            for (_, v) in ops.iter().filter(|o| o.0 == "remove") {
                let gone = items(v);
                for part in [&mut pre, &mut seed, &mut post] {
                    part.retain(|(x, _, level)| *level == g.level || !gone.iter().any(|y| y.same(x)));
                }
            }
            if let Some(v) = whole {
                seed = items(v).iter().map(|v| (v, g.by, g.level)).collect();
                seeded = Some(Given { v, ..*g });
            }
            let mut front: Part = vec![];
            for (op, v) in &ops {
                let new = items(v).iter().map(|v| (v, g.by, g.level));
                match *op {
                    "prepend" if !skip[0] => front.extend(new),
                    "append" if !skip[1] => post.extend(new),
                    _ => {}
                }
            }
            if !front.is_empty() {
                front.append(&mut pre);
                pre = front;
            }
            mixed |= matches!(g.v.kind, Kind::Block(_)) && ops.iter().any(|o| o.0 != "seed");
        }
        if let Some(([a, b], _)) = open {
            self.conflict(&cell, &[(a, String::new()), (b, String::new())], NO_RANK);
            return None;
        }
        let mut items = Vec::with_capacity(pre.len() + seed.len() + post.len());
        for (v, by, _) in pre.into_iter().chain(seed).chain(post) {
            items.extend(self.fold(e, &[Given { v, by, level: ABOVE }], cell));
        }
        Some(Item { val: Val::List { items, mixed }, ty, at: Origin { by: top.by, pos: top.v.span.start } })
    }

    fn fold_map(&mut self, ty: &'a Ty, e: &'a Ty, given: &[Given<'a>], cell: Cell) -> Option<Item<'a>> {
        let top = given.last()?;
        let mut mixed = false;
        // Per key what is given for it, and whether that came with the whole map or was put into it.
        let mut entries: Vec<(&'a Value, Vec<(Given<'a>, bool)>)> = vec![];
        let mut seeded: Option<Given<'a>> = None;
        let mut open: Option<[Given<'a>; 2]> = None;
        for g in given {
            let ops = ops(g.v)?;
            let reset = find(&ops, "reset");
            let whole = reset.or(find(&ops, "seed"));
            if let Some(new) = whole {
                open = seeded.filter(|o| o.level == g.level && !new.same(o.v)).map(|o| [o, *g]);
            }
            if find(&ops, "reset").is_some() {
                entries.clear();
            }
            for (_, v) in ops.iter().filter(|o| o.0 == "remove") {
                let gone = items(v);
                for x in entries.iter_mut().filter(|x| gone.iter().any(|k| k.same(x.0))) {
                    x.1.retain(|v| v.0.level == g.level);
                }
            }
            if let Some(v) = whole {
                entries.iter_mut().for_each(|x| x.1.retain(|v| !v.1));
                seeded = Some(Given { v, ..*g });
            }
            entries.retain(|x| !x.1.is_empty());
            for (op, v) in &ops {
                let Kind::Map(m) = &v.kind else { continue };
                for x in m {
                    let new = (Given { v: &x.value, by: g.by, level: g.level + ABOVE }, *op != "put");
                    match entries.iter_mut().find(|y| y.0.same(&x.key)) {
                        // The same key twice in one text; the check has reported it.
                        Some(y) if y.1.iter().any(|v| v.0.level == new.0.level && v.0.by == g.by) => {}
                        Some(y) => y.1.push(new),
                        None => entries.push((&x.key, vec![new])),
                    }
                }
            }
            mixed |= matches!(g.v.kind, Kind::Block(_)) && ops.iter().any(|o| o.0 != "seed");
        }
        if let Some([a, b]) = open {
            self.conflict(&cell, &[(a, String::new()), (b, String::new())], NO_RANK);
            return None;
        }
        let mut out = Vec::with_capacity(entries.len());
        for (k, given) in entries {
            let given: Vec<_> = given.into_iter().map(|g| g.0).collect();
            let name = format!("{}[{}]", cell.name, literal(k));
            if let Some(item) = self.fold(e, &given, Cell { name: &name, ..cell }) {
                out.push((k, item));
            }
        }
        Some(Item { val: Val::Map { entries: out, mixed }, ty, at: Origin { by: top.by, pos: top.v.span.start } })
    }
}

const NO_RANK: &str = "; escape: a differentiating specificity rank";

/// Where a value belongs, for errors about it.
#[derive(Clone, Copy)]
struct Cell<'n> {
    name: &'n str,
    owner: &'n str,
    /// The nearest block in the module's own file.
    site: Pos,
}

fn holds_rules(ty: &Ty) -> bool {
    matches!(ty, Ty::List(e) | Ty::Map(_, e) if **e == Ty::Rule)
}

/// A list or a map as operations: a plain one is a `seed`. None when it is neither.
fn ops(v: &Value) -> Option<Vec<(&str, &Value)>> {
    match &v.kind {
        Kind::List(_) | Kind::Map(_) => Some(vec![("seed", v)]),
        Kind::Block(b) => Some(b.props.iter().map(|p| (&*p.name.text, &p.value)).collect()),
        _ => None,
    }
}

fn find<'v>(ops: &[(&str, &'v Value)], op: &str) -> Option<&'v Value> {
    ops.iter().find(|o| o.0 == op).map(|o| o.1)
}

fn items(v: &Value) -> &[Value] {
    if let Kind::List(l) = &v.kind { l } else { &[] }
}

fn is_empty(v: &Value) -> bool {
    matches!(&v.kind, Kind::List(l) if l.is_empty())
}
