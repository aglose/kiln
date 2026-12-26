//! From the dependencies of a module to its class path, with Gradle's result: the same libraries, versions and order. The order is a trace of how Gradle walks the graph, so this walks the same way; what looks roundabout here is so on purpose. Names follow Gradle's `NodeState`, `EdgeState`, `ModuleResolveState`, `SelectorState`.
use crate::{choose::{choose, Request}, model::*, repos::Repo, version::{self, Ask}};
use std::{cmp::Ordering, collections::{BTreeSet, HashMap, VecDeque}, rc::Rc, sync::Arc};

/// Where the graph gets what it needs to know.
pub trait Source {
    fn component(&self, id: &Id, version: &str) -> Result<Arc<Component>, String>;
    /// Whether this version was published. An error if that cannot be found out.
    fn has(&self, id: &Id, version: &str) -> Result<bool, String> { self.component(id, version).map(|_| true) }
    /// The highest version that is accepted and not refused.
    fn newest(&self, id: &Id, ask: &Ask, refused: &dyn Fn(&str) -> bool) -> Result<String, String>;
    /// These will be asked for next.
    fn ahead(&self, _: &[(Id, Text)]) {}
}

/// Which modules are left out: a group, a name, or one pair. Always in the shortest form, so equal ones look equal.
#[derive(Debug, Clone, Default, PartialEq)]
struct Filter { all: bool, groups: BTreeSet<Text>, names: BTreeSet<Text>, pairs: BTreeSet<Id> }
impl Filter {
    fn of(l: &[Id]) -> Filter { let mut f = Filter::default(); for (g, n) in l { match (&**g, &**n) { ("*", "*") => f.all = true, ("*", _) => { f.names.insert(n.clone()); } (_, "*") => { f.groups.insert(g.clone()); } _ => { f.pairs.insert((g.clone(), n.clone())); } } } f.tidy() }
    fn tidy(mut self) -> Filter { if self.all { return Filter { all: true, ..Default::default() }; } let (g, n) = (&self.groups, &self.names); self.pairs.retain(|p| !g.contains(&p.0) && !n.contains(&p.1)); self }
    fn has(&self, id: &Id) -> bool { self.all || self.groups.contains(&id.0) || self.names.contains(&id.1) || self.pairs.contains(id) }
    fn empty(&self) -> bool { !self.all && self.groups.is_empty() && self.names.is_empty() && self.pairs.is_empty() }
    fn or(&self, o: &Filter) -> Filter { if o.empty() { return self.clone(); } if self.empty() { return o.clone(); } Filter { all: self.all || o.all, groups: &self.groups | &o.groups, names: &self.names | &o.names, pairs: &self.pairs | &o.pairs }.tidy() }
    fn and(&self, o: &Filter) -> Filter {
        if self.all || self == o { return o.clone(); } if o.all { return self.clone(); } if self.empty() || o.empty() { return Filter::default(); }
        let mut pairs: BTreeSet<Id> = self.pairs.iter().filter(|p| o.has(p)).chain(o.pairs.iter().filter(|p| self.has(p))).cloned().collect();
        for (a, b) in [(self, o), (o, self)] { for g in &a.groups { for n in &b.names { pairs.insert((g.clone(), n.clone())); } } } Filter { all: false, groups: &self.groups & &o.groups, names: &self.names & &o.names, pairs }.tidy()
    }
}
type Strict = Rc<BTreeSet<usize>>;

#[derive(PartialEq, Eq, Hash)] struct Key { module: usize, asked: Option<Id>, version: Want, attributes: Vec<(Text, Text)>, capabilities: Vec<Id>, ignore: bool }
struct Selector { module: usize, want: Want, ask: Ask, force: bool, limits: bool, attributes: Vec<(Text, Text)>, uses: u32, resolved: bool, reusable: bool, marked: bool, result: Option<Result<Text, String>> }
struct Module { id: Id, selectors: Vec<usize>, forced: bool, defer: bool, versions: Vec<usize>, selected: Option<usize>, hard: u32, waiting: Vec<usize>, unattached: Vec<usize>, changes: u32 }
struct Comp { module: usize, version: Text, nodes: Vec<usize>, refused: bool, what: Option<Result<Arc<Component>, String>> }
struct Edge { from: usize, dep: u32, module: usize, limits: bool, endorse: bool, through: bool, only_file: bool, targets: Vec<usize>, selector: Option<usize>, unattached: bool, inherited: Rc<Filter>, own: Rc<Filter>, error: Option<String> }
struct Node { comp: usize, what: Arc<Component>, variant: usize, root: bool, incoming: Vec<usize>, outgoing: Vec<usize>, queued: bool, through: u32, edges: Option<Rc<Vec<usize>>>, allowed: Option<Rc<Vec<usize>>>, activated: Vec<(usize, Vec<usize>)>, upcoming: Vec<usize>, again: Vec<usize>, visited: bool, before: Option<(Rc<Filter>, Strict)>, filter: Option<(usize, Rc<Filter>)>, above: Strict, own: Option<Strict>, endorsed: Option<Strict>, exclude: Rc<Filter> }
impl Node { fn v(&self) -> &Variant { &self.what.variants[self.variant] } }

/// What the project says about libraries wherever they are asked for.
#[derive(Debug, Default)]
pub struct Rules { /// This version, whatever others ask for.
    pub force: HashMap<Id, Text>, /// Another library, or a module, in its place.
    pub replace: HashMap<Id, (Id, Text)>, /// Libraries that must have the same version as far as they were published in it: for each group of them the patterns that name them.
    pub align: Vec<Vec<String>> }
impl Rules { fn target(&self, d: &Dep) -> Id { let id = (d.group.clone(), d.name.clone()); self.replace.get(&id).map_or(id, |r| r.0.clone()) } }

pub struct Graph<'a> { source: &'a dyn Source, request: &'a Request, rules: &'a Rules, modules: Vec<Module>, ids: HashMap<Id, usize>, comps: Vec<Comp>, nodes: Vec<Node>, edges: Vec<Edge>, selectors: Vec<Selector>, keys: HashMap<Key, usize>, queue: VecDeque<usize>, strict: bool, none: Rc<Filter>, nothing: Strict, /// The versions that alignment asks for.
    aligned: HashMap<Id, Text>, pub steps: usize }

/// One thing on the class path.
#[derive(Debug, Clone)]
pub struct Item { pub id: Id, pub version: Text, pub component: Arc<Component>, pub variant: usize, pub files: Vec<File>, /// Places in the list of what it depends on.
    pub deps: Vec<usize>, /// Whether something wants more of it than one of its files.
    pub through: bool, pub root: bool }
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct File { pub name: Text, /// Relative to the folder of the version.
    pub url: Text, /// `jar`, `aar`, or something else that no class path takes.
    pub kind: Text, pub sha256: Option<Text>, /// A `.jar` with the same name will do.
    pub or_jar: bool, pub may_miss: bool }

impl<'a> Graph<'a> {
    /// `root` is what the class path asks for, in Gradle's order: by the name of the configuration, in each first dependencies, then constraints.
    pub fn resolve(id: Id, root: Variant, source: &'a dyn Source, request: &'a Request, rules: &'a Rules) -> Result<Vec<Item>, Vec<String>> {
        let mut g = Graph::new(id, root, source, request, rules); g.run();
        // Gradle aligns with a platform that exists only in the graph. Which version it has is known once its members are, so the walk goes on from there until nothing moves.
        let mut top = vec![None; rules.align.len()]; let mut rounds = 0;
        loop {
            let (next, fits) = g.align(&mut top).map_err(|e| vec![e])?; if fits || next == g.aligned { break; }
            rounds += 1; if rounds > 100 { return Err(vec!["the aligned libraries do not settle on one version".into()]); }
            g.aligned = next; for m in 0..g.modules.len() { if g.aligned.contains_key(&g.modules[m].id) && !g.modules[m].selectors.is_empty() { g.modules[m].defer = false; g.update_selection(m); } } g.run();
        }
        let bad = g.errors(); if bad.is_empty() { Ok(g.items()) } else { Err(bad) }
    }
    /// What the members of each aligned group must have: the version that one of them is bound to, or else the highest that any had so far. And whether all have it already.
    fn align(&self, top: &mut [Option<Text>]) -> Result<(HashMap<Id, Text>, bool), String> {
        let (mut out, mut fits) = (HashMap::new(), true);
        for (patterns, top) in self.rules.align.iter().zip(top) {
            let members: Vec<(&Module, &Text)> = self.modules.iter().filter_map(|m| { let c = &self.comps[m.selected?]; (&*m.id.0 != PROJECT && !c.version.is_empty() && c.nodes.iter().any(|&n| self.selected(n)) && patterns.iter().any(|p| Repo::matches(p, &m.id, Some(&c.version)))).then_some((m, &c.version)) }).collect();
            let bound = version::best(members.iter().filter(|(m, _)| m.selectors.iter().any(|&s| { let s = &self.selectors[s]; s.force || !s.want.strictly.is_empty() })).map(|x| &**x.1));
            let Some(v) = bound.or_else(|| version::best(members.iter().map(|x| &**x.1).chain(top.as_deref()))).map(Text::from) else { continue };
            for (m, own) in members { if *own == v || self.source.has(&m.id, &v)? { fits &= *own == v; out.insert(m.id.clone(), v.clone()); } }
            *top = Some(v);
        }
        Ok((out, fits))
    }
    fn new(id: Id, root: Variant, source: &'a dyn Source, request: &'a Request, rules: &'a Rules) -> Graph<'a> {
        let nothing: Strict = Default::default(); let mut g = Graph { source, request, rules, modules: vec![], ids: HashMap::new(), comps: vec![], nodes: vec![], edges: vec![], selectors: vec![], keys: HashMap::new(), queue: VecDeque::new(), strict: false, none: Rc::new(Filter::default()), nothing, aligned: HashMap::new(), steps: 0 };
        let m = g.module(&id); let what = Arc::new(Component { variants: vec![root], from: usize::MAX }); let c = g.comp(m, &"local".into()); g.modules[m].selected = Some(c); let n = g.add_node(c, what, 0, true); g.more(n); g
    }
    fn module(&mut self, id: &Id) -> usize { if let Some(&m) = self.ids.get(id) { return m; } let m = self.modules.len(); self.modules.push(Module { id: id.clone(), selectors: vec![], forced: false, defer: false, versions: vec![], selected: None, hard: 0, waiting: vec![], unattached: vec![], changes: 0 }); self.ids.insert(id.clone(), m); m }
    fn comp(&mut self, m: usize, v: &Text) -> usize { if let Some(&c) = self.modules[m].versions.iter().find(|&&c| self.comps[c].version == *v) { return c; } let c = self.comps.len(); self.comps.push(Comp { module: m, version: v.clone(), nodes: vec![], refused: false, what: None }); self.modules[m].versions.push(c); c }
    fn load(&mut self, c: usize) -> Result<Arc<Component>, String> { if self.comps[c].what.is_none() { let id = &self.modules[self.comps[c].module].id; let v = &self.comps[c].version; let r = if v.is_empty() { Err("nobody says which version".to_string()) } else { self.source.component(id, v) }; self.comps[c].what = Some(r); } self.comps[c].what.clone().unwrap() }
    fn node(&mut self, c: usize, what: &Arc<Component>, variant: usize) -> usize { if let Some(&n) = self.comps[c].nodes.iter().find(|&&n| self.nodes[n].variant == variant && !self.nodes[n].root) { return n; } self.add_node(c, what.clone(), variant, false) }
    fn add_node(&mut self, c: usize, what: Arc<Component>, variant: usize, root: bool) -> usize {
        let v = &what.variants[variant]; if v.deps.iter().any(|d| !d.version.strictly.is_empty()) { self.strict = true; } let exclude = if v.exclude.is_empty() { self.none.clone() } else { Rc::new(Filter::of(&v.exclude)) }; let n = self.nodes.len();
        self.nodes.push(Node { comp: c, what, variant, root, incoming: vec![], outgoing: vec![], queued: false, through: 0, edges: None, allowed: None, activated: vec![], upcoming: vec![], again: vec![], visited: false, before: None, filter: None, above: self.nothing.clone(), own: None, endorsed: None, exclude }); self.comps[c].nodes.push(n); n
    }
    fn more(&mut self, n: usize) { if !self.nodes[n].queued { self.nodes[n].queued = true; self.queue.push_back(n); } }
    fn fewer(&mut self, n: usize) { if !self.nodes[n].queued { self.nodes[n].queued = true; self.queue.push_front(n); } }
    fn selected(&self, n: usize) -> bool { self.nodes[n].root || !self.nodes[n].incoming.is_empty() }
    fn dep(&self, e: usize) -> &Dep { &self.nodes[self.edges[e].from].v().deps[self.edges[e].dep as usize] }

    fn run(&mut self) {
        while let Some(n) = self.queue.pop_front() {
            self.nodes[n].queued = false; self.steps += 1; if !self.selected(n) { self.remove_outgoing(n); continue; }
            let mut found = vec![]; self.visit(n, &mut found);
            for &e in &found { if let Some(s) = self.edges[e].selector { let x = &self.selectors[s]; let m = x.module; if (x.reusable || !x.resolved) && !self.modules[m].selectors.is_empty() { self.update_selection(m); } } }
            let next: Vec<(Id, Text)> = found.iter().filter(|&&e| !self.edges[e].limits).filter_map(|&e| { let m = &self.modules[self.edges[e].module]; let c = &self.comps[m.selected?]; (c.what.is_none() && !c.version.is_empty()).then(|| (m.id.clone(), c.version.clone())) }).collect(); if next.len() > 1 { self.source.ahead(&next); }
            for e in found { self.attach(e); }
        }
    }

    // --- versions
    fn update_selection(&mut self, m: usize) {
        if std::mem::take(&mut self.modules[m].defer) { return; } let Some(new) = self.best(m) else { return };
        match self.modules[m].selected { None => self.modules[m].selected = Some(new), Some(old) if old == new => {} Some(old) => { self.modules[m].changes += 1; if self.modules[m].changes > 1000 && version::compare(&self.comps[new].version, &self.comps[old].version) != Ordering::Greater { return; } self.change(m, old, new) } }
    }
    fn change(&mut self, m: usize, old: usize, new: usize) {
        self.modules[m].selected = Some(new); for n in self.comps[old].nodes.clone() { for e in self.nodes[n].incoming.clone() { self.retarget(e); } }
        for s in self.modules[m].selectors.clone() { self.selectors[s].resolved = true; self.selectors[s].reusable = false; } for e in self.modules[m].unattached.clone() { self.retarget(e); }
    }
    fn refuses(&self, m: usize, v: &str) -> bool { self.modules[m].selectors.iter().any(|&s| { let w = &self.selectors[s].want; (!w.strictly.is_empty() && !Ask::parse(&w.strictly).accepts(v)) || w.rejects.iter().any(|r| Ask::parse(r).accepts(v)) }) }
    fn ask(&mut self, m: usize, s: usize, a: &Ask) -> Result<Text, String> { self.selectors[s].reusable = false; self.selectors[s].resolved = true;
        if let Some(Ok(r)) = &self.selectors[s].result { if !self.refuses(m, r) || !a.dynamic() { return Ok(r.clone()); } } else if let Some(r) = &self.selectors[s].result { return r.clone(); }
        let r = match a { Ask::Nothing => Ok("".into()), Ask::Exact(v) => Ok(v.as_str().into()), a => self.source.newest(&self.modules[m].id, a, &|v| self.refuses(m, v)).map(Into::into) }; self.selectors[s].result = Some(r.clone()); r }
    /// The version that all requests that are there now lead to.
    fn best(&mut self, m: usize) -> Option<usize> {
        let l = self.modules[m].selectors.clone(); let mut got: Vec<(usize, Result<Text, String>)> = vec![];
        let improve = |got: &mut Vec<(usize, Result<Text, String>)>, me: &Graph, c: &Text| { let mut any = false; for (s, old) in got.iter_mut() { if let Ok(o) = old { if o.is_empty() || o == c || (me.selectors[*s].ask.accepts(c) && version::compare(c, o) == Ordering::Less) { *old = Ok(c.clone()); any = true; } } } any };
        for &s in &l {
            let a = self.selectors[s].ask.clone(); let known = if a.dynamic() && matches!(a, Ask::Latest | Ask::Prefix(_)) { None } else { got.iter().find_map(|g| g.1.as_ref().ok().filter(|v| !v.is_empty() && a.accepts(v))).cloned() };
            if let Some(v) = known { self.selectors[s].resolved = true; got.push((s, Ok(v))); continue; } let r = self.ask(m, s, &a); if let (Ok(v), true) = (&r, l.len() > 1) { improve(&mut got, self, v); } got.push((s, r));
        }
        let mut prefer: Vec<Text> = l.iter().map(|&s| self.selectors[s].want.prefers.clone()).filter(|p| !p.is_empty()).collect(); prefer.sort_by(|a, b| version::compare(b, a)); for p in prefer { if improve(&mut got, self, &p) { break; } }
        let pick = if let Some(f) = got.iter().find(|g| self.selectors[g.0].force) { f.1.clone().ok()? } else {
            let mut c: Vec<Text> = vec![]; for (_, v) in &got { if let Ok(v) = v { if !c.contains(v) { c.push(v.clone()); } } } if c.len() > 1 { c.retain(|v| !v.is_empty()); }
            // If they differ but rank the same, the first one counts.
            c.reverse(); let v = version::best(c.iter().map(|v| &**v))?; v.into() };
        let pick = match self.aligned.get(&self.modules[m].id) { Some(v) if !pick.is_empty() && !self.refuses(m, v) && !got.iter().any(|g| self.selectors[g.0].force) => v.clone(), _ => pick };
        let refused = self.refuses(m, &pick); let c = self.comp(m, &pick); if refused { self.comps[c].refused = true; } Some(c)
    }
    fn before(&self, a: usize, b: usize) -> Ordering { // Less: `a` comes first.
        let (x, y) = (&self.selectors[a], &self.selectors[b]); let dynamic = |s: &Selector| (s.ask != Ask::Latest, s.ask.dynamic() && s.ask != Ask::Latest); let v = |s: &Selector| match &s.ask { Ask::Nothing => "".to_string(), Ask::Exact(v) => v.clone(), _ => s.want.requires.to_string() };
        dynamic(x).cmp(&dynamic(y)).then_with(|| version::compare(&v(y), &v(x))).then_with(|| version::compare(&y.want.prefers, &x.want.prefers))
    }
    fn use_selector(&mut self, s: usize, defer: bool) {
        self.selectors[s].uses += 1; if self.selectors[s].uses > 1 { return; } let m = self.selectors[s].module; let l = &self.modules[m].selectors;
        let at = if l.is_empty() || self.modules[m].forced { l.len() } else if l.len() == 1 { (self.before(l[0], s) != Ordering::Greater) as usize } else {
            // As Java's binary search does it: among equals it can land anywhere, and Gradle goes on from there only if that is not the very first place.
            let (mut low, mut high) = (0i32, l.len() as i32 - 1); let mut at = None; while low <= high { let mid = (low + high) / 2; match self.before(l[mid as usize], s) { Ordering::Less => low = mid + 1, Ordering::Greater => high = mid - 1, Ordering::Equal => { at = Some(mid as usize); break; } } }
            match at { None => low as usize, Some(mut i) => { while i > 0 && i < l.len() && self.before(l[i], s) == Ordering::Equal { i += 1; } i } } };
        let force = self.selectors[s].force; let x = &mut self.modules[m]; x.defer = defer; x.selectors.insert(at, s); x.forced |= force;
    }
    fn release(&mut self, s: usize) -> bool {
        self.selectors[s].uses -= 1; if self.selectors[s].uses > 0 { return false; } let m = self.selectors[s].module; self.modules[m].selectors.retain(|x| *x != s);
        let x = &mut self.selectors[s]; let mut needs = false; if x.resolved { x.reusable = true; needs = !std::mem::replace(&mut x.marked, true); } x.resolved = false; needs
    }
    fn selector_for(&mut self, e: usize) -> usize {
        let (from, module, limits) = { let x = &self.edges[e]; (x.from, x.module, x.limits) }; let d = self.dep(e); let forced = self.rules.force.get(&self.modules[module].id); let other = if self.rules.replace.is_empty() { None } else { self.rules.replace.get_key_value(&(d.group.clone(), d.name.clone())) }; let force = d.force || forced.is_some(); let ignore = !force && self.nodes[from].above.contains(&module);
        let k = Key { module, asked: other.map(|o| o.0.clone()), version: d.version.clone(), attributes: d.attributes.clone(), capabilities: d.capabilities.clone(), ignore }; if let Some(&s) = self.keys.get(&k) { if force && !self.selectors[s].force { self.selectors[s].force = true; self.selectors[s].resolved = false; } return s; }
        let want = if ignore { Want::default() } else if let Some(v) = forced.or(other.map(|o| &o.1.1)) { Want::of(v) } else { d.version.clone() }; let ask = Ask::parse(if want.strictly.is_empty() { &want.requires } else { &want.strictly }); let attributes = d.attributes.clone();
        let s = self.selectors.len(); self.selectors.push(Selector { module, want, ask, force, limits, attributes, uses: 0, resolved: false, reusable: false, marked: false, result: None }); self.keys.insert(k, s); s
    }
    fn compute_selector(&mut self, e: usize, defer: bool) -> bool { let new = self.selector_for(e); if self.edges[e].selector == Some(new) { return false; } if let Some(s) = self.edges[e].selector.take() { self.release(s); } self.use_selector(new, defer); self.edges[e].selector = Some(new); true }

    // --- edges
    fn unattach(&mut self, e: usize) { if !self.edges[e].unattached { self.edges[e].unattached = true; let m = self.edges[e].module; self.modules[m].unattached.push(e); } }
    fn attached(&mut self, e: usize) { if self.edges[e].unattached { self.edges[e].unattached = false; let m = self.edges[e].module; self.modules[m].unattached.retain(|x| *x != e); } }
    fn attach(&mut self, e: usize) {
        let Some(s) = self.edges[e].selector else { return }; if !self.selectors[s].resolved { return; } if let Some(Err(x)) = &self.selectors[s].result { self.edges[e].error = Some(x.clone()); return; }
        let m = self.edges[e].module; let Some(c) = self.modules[m].selected else { return }; self.edges[e].targets.clear(); self.edges[e].error = None;
        if self.edges[e].limits {
            for u in self.modules[m].unattached.clone() { if !self.edges[u].limits { self.attach(u); } } self.edges[e].targets = self.comps[c].nodes.iter().copied().filter(|&n| !self.nodes[n].root && self.selected(n)).collect();
        } else {
            let root = self.comps[c].nodes.first().is_some_and(|&n| self.nodes[n].root); let what = match self.load(c) { Ok(w) => w, Err(x) => { self.edges[e].error = Some(x); return; } }; let _ = root;
            let d = self.dep(e); let mut extra = d.attributes.clone(); for &x in &self.modules[m].selectors { let x = &self.selectors[x]; if x.limits { for a in &x.attributes { if !extra.iter().any(|b| b.0 == a.0) { extra.push(a.clone()); } } } }
            match choose(&self.modules[m].id, &what.variants, self.request, &extra, &d.capabilities, d.files.first().and_then(|f| f.classifier.as_deref())) { Ok(v) => { let n = self.node(c, &what, v); self.edges[e].targets = vec![n]; } Err(x) => { self.edges[e].error = Some(x); return; } }
        }
        for t in self.edges[e].targets.clone() { self.add_incoming(t, e); } if !self.edges[e].targets.is_empty() { self.attached(e); }
    }
    fn detach(&mut self, e: usize) { for t in std::mem::take(&mut self.edges[e].targets) { self.remove_incoming(t, e); } }
    fn retarget(&mut self, e: usize) { self.detach(e); if self.edges[e].selector.is_some() { self.attach(e); if self.edges[e].targets.is_empty() { self.unattach(e); } } }
    fn add_incoming(&mut self, n: usize, e: usize) {
        if self.nodes[n].incoming.contains(&e) { return; } let through = self.edges[e].through as u32; let x = &mut self.nodes[n]; x.filter = None; x.incoming.push(e); x.through += through; self.endorsed_again(n, e);
        if self.strict { let v = self.via(e); let l = self.nodes[n].incoming.len(); let v = if l == 1 { v } else { Rc::new(&*self.nodes[n].above & &*v) }; self.set_above(n, v); } self.more(n);
    }
    fn remove_incoming(&mut self, n: usize, e: usize) { let Some(i) = self.nodes[n].incoming.iter().position(|x| *x == e) else { return }; let through = self.edges[e].through as u32; let x = &mut self.nodes[n]; x.filter = None; x.incoming.remove(i); x.through -= through; self.endorsed_again(n, e); self.above_again(n); self.fewer(n); }
    fn endorsed_again(&mut self, n: usize, e: usize) { if !self.edges[e].endorse { return; } let from = self.edges[e].from; self.endorsement_changed(from); for o in self.nodes[from].outgoing.clone() { for t in self.edges[o].targets.clone() { if t != n { self.more(t); } } } }

    // --- strict versions of those above
    fn above_again(&mut self, n: usize) { if !self.strict { return; } let mut all: Option<Strict> = None; for e in self.nodes[n].incoming.clone() { if !self.selected(self.edges[e].from) { continue; } let v = self.via(e); all = Some(match all { None => v, Some(a) => Rc::new(&*a & &*v) }); if all.as_ref().unwrap().is_empty() { break; } } let v = all.unwrap_or_default(); self.set_above(n, v); }
    fn set_above(&mut self, n: usize, v: Strict) { if self.nodes[n].above == v { return; } self.nodes[n].above = v; self.below_again(n); }
    fn below_again(&mut self, n: usize) { for o in self.nodes[n].outgoing.clone() { for t in self.edges[o].targets.clone() { self.above_again(t); } } }
    fn endorsement_changed(&mut self, n: usize) { if !self.strict { return; } self.nodes[n].endorsed = None; self.below_again(n); }
    fn via(&mut self, e: usize) -> Strict {
        let from = self.edges[e].from; let endorsed = self.endorsed(from); let x = &self.nodes[from]; let own = x.own.clone().unwrap_or_default(); if endorsed.is_empty() { return if own.is_empty() { x.above.clone() } else { Rc::new(&*own | &*x.above) }; }
        let mut v = &*own | &*x.above; let mine = if self.edges[e].endorse { self.edges[e].targets.first().and_then(|&t| self.nodes[t].own.clone()) } else { None }; v.extend(endorsed.iter().filter(|m| !mine.as_ref().is_some_and(|o| o.contains(m)))); Rc::new(v)
    }
    fn endorsed(&mut self, n: usize) -> Strict { if let Some(x) = &self.nodes[n].endorsed { return x.clone(); } let mut all = BTreeSet::new(); for o in self.nodes[n].outgoing.clone() { if self.edges[o].endorse { for t in self.edges[o].targets.clone() { if self.nodes[t].own.is_none() { let f = self.filter(t); let l = self.allowed(t, &f); self.set_own(t, &l); } all.extend(self.nodes[t].own.iter().flat_map(|o| o.iter().copied())); } } } let r = Rc::new(all); self.nodes[n].endorsed = Some(r.clone()); r }
    fn set_own(&mut self, n: usize, l: &[usize]) {
        if !self.strict { self.nodes[n].own = Some(self.nothing.clone()); return; } let v: Strict = Rc::new(l.iter().filter(|&&e| !self.dep(e).version.strictly.is_empty()).map(|&e| self.edges[e].module).collect()); let old = self.nodes[n].own.replace(v.clone()); if old.is_none_or(|o| o == v) { return; }
        for e in self.nodes[n].incoming.clone() { if self.edges[e].endorse { let f = self.edges[e].from; self.endorsement_changed(f); self.above_again(n); } } self.below_again(n);
    }

    // --- nodes
    fn filter(&mut self, n: usize) -> Rc<Filter> {
        if self.nodes[n].v().elsewhere { let mut f = Filter::default(); for &e in &self.nodes[n].incoming { f = f.or(&self.edges[e].inherited); } return if f.empty() { self.none.clone() } else { Rc::new(f) }; }
        // Behind an entry that only points here, the edges to that entry count.
        let mut of = n; while let [e] = self.nodes[of].incoming[..] { let f = self.edges[e].from; if !self.nodes[f].v().elsewhere { break; } of = f; }
        let count = self.nodes[of].incoming.len(); if let Some((c, f)) = &self.nodes[n].filter { if *c == count { return f.clone(); } }
        let mut paths: Option<Filter> = None; let mut own = (*self.nodes[n].exclude).clone();
        for &e in &self.nodes[of].incoming { let e = &self.edges[e]; if e.limits { own = own.or(&e.own); } else if e.through { let x = e.inherited.or(&e.own); paths = Some(match paths { None => x, Some(p) => p.and(&x) }); } }
        let f = own.or(&paths.unwrap_or_default()); let f = if f.empty() { self.none.clone() } else { Rc::new(f) }; self.nodes[n].filter = Some((count, f.clone())); f
    }
    fn all_edges(&mut self, n: usize) -> Rc<Vec<usize>> {
        if let Some(l) = &self.nodes[n].edges { return l.clone(); } let what = self.nodes[n].what.clone(); let v = &what.variants[self.nodes[n].variant]; let mut l = Vec::with_capacity(v.deps.len()); let alone = self.nodes[n].through == 0 && v.elsewhere;
        for (i, d) in v.deps.iter().enumerate() {
            // The module is only entered in the list of modules when the edge is.
            let own = if d.exclude.is_empty() { self.none.clone() } else { Rc::new(Filter::of(&d.exclude)) }; let e = self.edges.len();
            self.edges.push(Edge { from: n, dep: i as u32, module: usize::MAX, limits: d.constraint, endorse: d.endorse, through: !d.constraint && !d.alone && !alone, only_file: d.alone && !d.files.is_empty(), targets: vec![], selector: None, unattached: false, inherited: self.none.clone(), own, error: None }); l.push(e);
        }
        let l = Rc::new(l); self.nodes[n].edges = Some(l.clone()); l
    }
    fn allowed(&mut self, n: usize, f: &Filter) -> Rc<Vec<usize>> {
        let l = self.all_edges(n); let what = self.nodes[n].what.clone(); let deps = &what.variants[self.nodes[n].variant].deps;
        let keep: Vec<usize> = l.iter().copied().filter(|&e| f.empty() || { let d = &deps[self.edges[e].dep as usize]; !f.has(&self.rules.target(d)) }).collect();
        for &e in &keep { if self.edges[e].module == usize::MAX { let d = &deps[self.edges[e].dep as usize]; let m = self.module(&self.rules.target(d)); self.edges[e].module = m; } } if keep.len() == l.len() { l } else { Rc::new(keep) }
    }
    fn visit(&mut self, n: usize, found: &mut Vec<usize>) {
        let f = self.filter(n); let above = self.nodes[n].above.clone(); let now = Some((f.clone(), above.clone()));
        if self.nodes[n].through == 0 && !self.nodes[n].root && (!self.nodes[n].v().elsewhere || self.nodes[n].incoming.iter().all(|&e| self.edges[e].only_file)) { self.remove_outgoing(n); if self.nodes[n].own.is_none() { let l = self.allowed(n, &f); self.set_own(n, &l); } self.nodes[n].before = now; return; }
        if self.nodes[n].visited {
            let (old, was) = self.nodes[n].before.clone().unwrap(); let same = old == f;
            if same || Some(self.allowed(n, &f)) == self.nodes[n].allowed {
                if !same { for e in self.nodes[n].outgoing.clone() { if !self.edges[e].limits { self.edges[e].inherited = f.clone(); } for t in self.edges[e].targets.clone() { self.nodes[t].filter = None; self.more(t); } } }
                if was != above { for e in self.nodes[n].outgoing.clone() { if self.compute_selector(e, false) { found.push(e); } for t in self.edges[e].targets.clone() { self.more(t); } } }
                for m in std::mem::take(&mut self.nodes[n].upcoming) { let Some(l) = self.nodes[n].activated.iter().find(|a| a.0 == m).map(|a| a.1.clone()) else { continue }; if self.modules[m].hard == 0 { self.wait(m, n); } else { for e in l { self.link(e, &f, false, found); } } }
                found.append(&mut self.nodes[n].again); self.nodes[n].before = now; return;
            }
        }
        self.remove_outgoing(n); self.nodes[n].activated.clear(); let l = self.allowed(n, &f); self.nodes[n].allowed = Some(l.clone()); self.set_own(n, &l);
        for &e in l.iter() {
            let m = self.edges[e].module; if self.edges[e].limits { let a = &mut self.nodes[n].activated; match a.iter_mut().find(|a| a.0 == m) { Some(x) => x.1.push(e), None => a.push((m, vec![e])) } if self.modules[m].hard == 0 { self.wait(m, n); } else { self.link(e, &f, false, found); } }
            else { let defer = self.add_hard(m); self.link(e, &f, defer, found); }
        }
        self.nodes[n].visited = true; self.nodes[n].before = now;
    }
    fn wait(&mut self, m: usize, n: usize) { let w = &mut self.modules[m].waiting; if !w.contains(&n) { w.push(n); } }
    fn add_hard(&mut self, m: usize) -> bool { self.modules[m].hard += 1; let w = std::mem::take(&mut self.modules[m].waiting); for &n in &w { if !self.nodes[n].upcoming.contains(&m) { self.nodes[n].upcoming.push(m); } self.fewer(n); } !w.is_empty() }
    fn link(&mut self, e: usize, f: &Rc<Filter>, defer: bool, found: &mut Vec<usize>) { if !self.edges[e].limits { self.edges[e].inherited = f.clone(); } self.compute_selector(e, defer); self.unattach(e); found.push(e); let n = self.edges[e].from; self.nodes[n].outgoing.push(e); }
    fn remove_outgoing(&mut self, n: usize) {
        if self.nodes[n].before.is_none() { return; }
        // Detaching an endorsed platform requeues its still-attached siblings.
        // Keep the outgoing list visible until the last edge is disconnected,
        // as Gradle does, or a later removal can put those nodes at the front.
        for i in 0..self.nodes[n].outgoing.len() {
            let e = self.nodes[n].outgoing[i];
            self.detach(e);
            self.disconnect(n, e);
        }
        self.nodes[n].outgoing.clear();
        for m in std::mem::take(&mut self.nodes[n].upcoming) { for e in self.modules[m].unattached.clone() { if self.edges[e].selector.is_some_and(|s| !self.selectors[s].resolved) { let f = self.edges[e].from; if !self.nodes[f].again.contains(&e) { self.nodes[f].again.push(e); } self.more(f); } } }
        if let Some(l) = self.nodes[n].allowed.take() { for &e in l.iter() { let m = self.edges[e].module; if self.edges[e].limits && self.modules[m].hard == 0 { self.modules[m].waiting.retain(|x| *x != n); } } }
        let x = &mut self.nodes[n]; x.before = None; x.visited = false; x.again.clear(); x.endorsed = None;
    }
    fn disconnect(&mut self, source: usize, e: usize) {
        let m = self.edges[e].module; self.attached(e); let needs = self.edges[e].selector.take().is_some_and(|s| self.release(s));
        if !self.edges[e].limits {
            self.modules[m].hard -= 1;
            if self.modules[m].hard == 0 { // Now it is only mentioned.
                let mut rest = vec![]; if let Some(c) = self.modules[m].selected { for n in self.comps[c].nodes.clone() { let l = std::mem::take(&mut self.nodes[n].incoming); if l.is_empty() { continue; } self.nodes[n].filter = None; self.nodes[n].through = 0; for &e in &l { self.endorsed_again(n, e); } let v = self.nothing.clone(); if self.strict { self.set_above(n, v); } self.fewer(n); rest.extend(l); } }
                for &e in &self.modules[m].unattached { self.edges[e].unattached = false; } rest.append(&mut self.modules[m].unattached);
                for c in rest { let f = self.edges[c].from; self.edges[c].targets.clear(); if f != source { self.nodes[f].outgoing.retain(|x| *x != c); if let Some(s) = self.edges[c].selector.take() { self.release(s); } } self.wait(m, f); } return;
            }
        }
        if needs && !self.modules[m].selectors.is_empty() && self.modules[m].selected.is_some() { self.update_selection(m); }
    }

    // --- the result
    fn errors(&self) -> Vec<String> {
        let name = |m: usize| { let i = &self.modules[m].id; if &*i.0 == PROJECT { i.1.to_string() } else { format!("{}:{}", i.0, i.1) } }; let comp = |c: usize| { let x = &self.comps[c]; if x.version.is_empty() || &*x.version == "local" { name(x.module) } else { format!("{}:{}", name(x.module), x.version) } }; let mut out: Vec<String> = vec![]; let mut say = |s: String| if !out.contains(&s) { out.push(s); };
        for n in 0..self.nodes.len() { if !self.selected(n) || self.modules[self.comps[self.nodes[n].comp].module].selected != Some(self.nodes[n].comp) { continue; }
            for &e in &self.nodes[n].outgoing { let x = &self.edges[e]; if x.limits || !x.targets.is_empty() { continue; } let what = match self.modules[x.module].selected { Some(c) => comp(c), None => name(x.module) }; say(format!("{what}, used by {}: {}", if self.nodes[n].root { "this module".into() } else { comp(self.nodes[n].comp) }, x.error.as_deref().unwrap_or("no version fits"))); }
            let c = self.nodes[n].comp; if self.comps[c].refused { let m = self.comps[c].module; let l: Vec<String> = self.modules[m].selectors.iter().map(|&s| { let w = &self.selectors[s].want; if !w.strictly.is_empty() { format!("strictly {}", w.strictly) } else if !w.rejects.is_empty() { format!("not {}", w.rejects.join(", ")) } else { w.requires.to_string() } }).filter(|s| !s.is_empty()).collect(); say(format!("{}: no version is right for all: {}", name(m), l.join("; "))); }
            // Two libraries that are the same thing under two names.
            let own = &self.modules[self.comps[c].module].id; for k in self.nodes[n].v().capabilities.iter().filter(|k| *k != own) { for o in 0..self.nodes.len() { if o == n || !self.selected(o) || self.modules[self.comps[self.nodes[o].comp].module].selected != Some(self.nodes[o].comp) { continue; } let v = self.nodes[o].v(); let oid = &self.modules[self.comps[self.nodes[o].comp].module].id; if v.capabilities.contains(k) || (v.capabilities.is_empty() && oid == k) { let (a, b) = (comp(c.min(self.nodes[o].comp)), comp(c.max(self.nodes[o].comp))); say(format!("{a} and {b} both contain {}:{}. Exclude one of them", k.0, k.1)); } } }
        }
        out
    }
    /// Those who use something come before it; whoever was named first comes first.
    fn order(&self) -> Vec<usize> {
        let mut state = vec![0u8; self.comps.len()]; let mut stack: Vec<usize> = self.modules.iter().filter_map(|m| m.selected).rev().collect(); let mut out = vec![];
        while let Some(&c) = stack.last() {
            if state[c] == 2 { stack.pop(); continue; }
            if state[c] == 0 { state[c] = 1; let mut users = vec![]; for &n in &self.comps[c].nodes { for &e in &self.nodes[n].incoming { let u = self.nodes[self.edges[e].from].comp; if state[u] == 0 { users.push(u); } } } if !users.is_empty() { stack.extend(users.into_iter().rev()); continue; } }
            state[c] = 2; stack.pop(); out.extend(self.comps[c].nodes.iter().copied().filter(|&n| self.selected(n)));
        }
        out
    }
    fn items(&self) -> Vec<Item> {
        let order = self.order(); let place: HashMap<usize, usize> = order.iter().enumerate().map(|(i, &n)| (n, i)).collect();
        order.iter().map(|&n| {
            let x = &self.nodes[n]; let c = &self.comps[x.comp]; let id = self.modules[c.module].id.clone(); let mut files: Vec<File> = vec![]; let mut add = |f: File| if !files.iter().any(|o| o.url == f.url) { files.push(f); };
            let hard: Vec<usize> = x.incoming.iter().copied().filter(|&e| !self.edges[e].limits).collect(); if hard.iter().any(|&e| self.dep(e).files.is_empty()) { for f in own_files(&x.v().files, &id.1, &c.version) { add(f); } }
            for e in hard { for f in &self.dep(e).files { let end = match &f.classifier { Some(k) => format!("-{k}.{}", f.extension), None => format!(".{}", f.extension) }; let name: Text = format!("{}-{}{end}", f.name, c.version).into(); add(File { url: name.clone(), name, kind: f.kind.clone(), sha256: None, or_jar: false, may_miss: false }); } }
            let mut deps = vec![]; for &e in &x.outgoing { if !self.edges[e].limits { for t in &self.edges[e].targets { let t = place[t]; if !deps.contains(&t) { deps.push(t); } } } } Item { id, version: c.version.clone(), component: x.what.clone(), variant: x.variant, files, deps, through: x.root || x.through > 0, root: x.root }
        }).collect()
    }
}
fn own_files(f: &Files, name: &str, version: &str) -> Vec<File> {
    let plain = |ext: &str, or_jar: bool, may_miss: bool| { let n: Text = format!("{name}-{version}.{ext}").into(); vec![File { url: n.clone(), name: n, kind: ext.into(), sha256: None, or_jar, may_miss }] };
    match f { Files::None => vec![], Files::Maybe => plain("jar", false, true), Files::Packaging(p) => plain(p, &**p != "jar", false), Files::Listed(l) => l.iter().map(|(n, u, s)| File { name: n.clone(), url: u.clone(), kind: u.rsplit('.').next().unwrap_or("").into(), sha256: s.clone(), or_jar: false, may_miss: false }).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{choose::Use, metadata::{self, ComponentRule}};

    /// Libraries by group:name:version with what they depend on, as `tests/static_tools.py` and the comparison with Gradle 9.3.1 have them.
    struct Published { all: HashMap<String, Vec<&'static str>>, rules: Vec<ComponentRule>, /// Nobody can say whether these are there.
        silent: Vec<&'static str> }
    fn dep(c: &str) -> Dep { let p: Vec<&str> = c.split(':').collect(); let v = p.get(2).copied().unwrap_or(""); Dep { group: p[0].into(), name: p[1].into(), version: v.strip_suffix("!!").map_or(Want::of(v), |s| Want { strictly: s.into(), requires: s.into(), ..Default::default() }), ..Default::default() } }
    impl Source for Published {
        fn component(&self, id: &Id, v: &str) -> Result<Arc<Component>, String> {
            let key = format!("{}:{}:{v}", id.0, id.1); let deps = self.all.get(&key).ok_or("not found")?;
            let side = |name: &str, usage: &str| Variant { name: name.into(), attributes: vec![(USAGE.into(), usage.into())], capabilities: vec![], deps: deps.iter().map(|d| dep(d)).collect(), files: Files::Packaging("jar".into()), elsewhere: false, exclude: vec![] };
            Ok(metadata::apply(&self.rules, id, v, Arc::new(Component { variants: vec![side("compile", "java-api"), side("runtime", "java-runtime")], from: 0 })))
        }
        fn has(&self, id: &Id, v: &str) -> Result<bool, String> { let key = format!("{}:{}:{v}", id.0, id.1); if self.silent.contains(&key.as_str()) { return Err(format!("{key}: no answer")); } Ok(self.all.contains_key(&key)) }
        fn newest(&self, _: &Id, _: &Ask, _: &dyn Fn(&str) -> bool) -> Result<String, String> { Err("nothing here asks for a range".into()) }
    }
    fn published(rules: Vec<ComponentRule>) -> Published {
        let all = [("f:core:1", vec![]), ("f:core:2", vec![]), ("f:core:3", vec![]), ("f:a:1", vec!["f:core:1"]), ("f:a:2", vec!["f:core:2", "z:new:1"]),
            ("f:b:1", vec!["f:core:1"]), ("f:b:2", vec!["f:core:2", "z:bnew:1"]), ("f:b:3", vec!["f:core:3"]), ("f:solo:1", vec!["f:core:1"]),
            ("z:new:1", vec![]), ("z:bnew:1", vec![]), ("z:extra:1", vec!["z:deep:1"]), ("z:deep:1", vec![]), ("z:bad:1", vec!["z:deep:1"]),
            ("h:lib:1", vec!["z:bad:1", "z:new:1"]), ("h:up:1", vec!["f:a:2"]), ("h:legacy:1", vec![]), ("h:modern:1", vec![])];
        Published { all: all.into_iter().map(|(k, v)| (k.to_string(), v)).collect(), rules, silent: vec![] }
    }
    fn walk(from: &Published, want: Use, rules: &Rules, asks: &[&str]) -> Result<String, Vec<String>> {
        let root = Variant { name: "root".into(), attributes: vec![], capabilities: vec![], deps: asks.iter().map(|d| dep(d)).collect(), files: Files::None, elsewhere: false, exclude: vec![] };
        let l = Graph::resolve((PROJECT.into(), ":x".into()), root, from, &Request::jvm(want, 17), rules)?;
        Ok(l[1..].iter().map(|i| format!("{}:{}:{}", i.id.0, i.id.1, i.version)).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn detaching_an_endorsed_platform_requeues_the_following_sibling_at_the_back() {
        // A version change drops a platform before dropping its sibling.
        // Gradle requeues the sibling while the platform is being removed.
        let root = Variant { name: "root".into(), attributes: vec![], capabilities: vec![],
            deps: vec![Dep { endorse: true, ..dep("f:core:1") }, dep("z:new:1")],
            files: Files::None, elsewhere: false, exclude: vec![] };
        let from = published(vec![]);
        let request = Request::jvm(Use::Compile, 17);
        let rules = Rules::default();
        let mut g = Graph::new((PROJECT.into(), ":x".into()), root, &from, &request, &rules);
        g.run();
        g.more(0);
        g.remove_outgoing(0);
        let names: Vec<_> = g.queue.iter().map(|&n| &*g.modules[g.comps[g.nodes[n].comp].module].id.1).collect();
        assert_eq!(names, ["core", ":x", "new"]);
    }

    #[test]
    fn aligns_as_gradles_virtual_platform_does() {
        let family = || Rules { align: vec![vec!["f:*".into()]], ..Default::default() };
        let go = |rules: &Rules, asks: &[&str]| walk(&published(vec![]), Use::Runtime, rules, asks).unwrap();
        // What Gradle 9.3.1 prints for the same poms with `belongsTo("f:virtual:${id.version}")`. `solo` was never published in 2, so it stays.
        assert_eq!(go(&family(), &["f:a:1", "f:b:2", "f:solo:1"]), "f:a:2 f:b:2 f:solo:1 f:core:2 z:bnew:1 z:new:1");
        assert_eq!(go(&family(), &["f:b:1", "f:solo:1", "h:up:1"]), "f:b:2 f:solo:1 h:up:1 f:a:2 f:core:2 z:new:1 z:bnew:1");
        // There is no a:3, and a:2 is not taken in its place.
        assert_eq!(go(&family(), &["f:a:1", "f:b:3", "f:solo:1"]), "f:a:1 f:b:3 f:solo:1 f:core:3");
        // One that is bound to a version binds the others, also downwards.
        assert_eq!(go(&family(), &["f:a:1!!", "f:b:2"]), "f:a:1 f:b:1 f:core:1");
        let mut forced = family(); forced.force.insert(("f".into(), "b".into()), "1".into());
        assert_eq!(go(&forced, &["f:a:2", "f:b:2"]), "f:a:1 f:b:1 f:core:1");
        assert_eq!(go(&family(), &["h:up:1", "z:extra:1", "f:solo:1", "f:b:1"]), "h:up:1 z:extra:1 f:solo:1 f:b:2 f:a:2 z:deep:1 f:core:2 z:new:1 z:bnew:1");
        // Without the rule each has what it was asked for in.
        assert_eq!(go(&Rules::default(), &["f:a:1", "f:b:2"]), "f:a:1 f:b:2 f:core:2 z:bnew:1");
    }

    #[test]
    fn an_unanswered_question_about_a_version_is_not_a_no() {
        let mut from = published(vec![]); from.silent.push("f:a:2");
        let rules = Rules { align: vec![vec!["f:*".into()]], ..Default::default() };
        assert_eq!(walk(&from, Use::Runtime, &rules, &["f:a:1", "f:b:2"]).unwrap_err(), ["f:a:2: no answer"]);
    }

    #[test]
    fn follows_changed_metadata_as_gradle_does() {
        let rule = |variants: &[&str], remove: &[&str]| ComponentRule { module: "h:lib".into(), variants: variants.iter().map(|v| v.to_string()).collect(), add: vec![dep("z:extra:1")], remove: remove.iter().map(|v| v.to_string()).collect(), capabilities: vec![] };
        let both = published(vec![rule(&[], &["z:bad"])]);
        for want in [Use::Runtime, Use::Compile] { assert_eq!(walk(&both, want, &Rules::default(), &["h:lib:1", "f:a:1"]).unwrap(), "h:lib:1 f:a:1 z:new:1 z:extra:1 f:core:1 z:deep:1"); }
        let one = published(vec![rule(&["runtime"], &[])]);
        assert_eq!(walk(&one, Use::Runtime, &Rules::default(), &["h:lib:1"]).unwrap(), "h:lib:1 z:bad:1 z:new:1 z:extra:1 z:deep:1");
        assert_eq!(walk(&one, Use::Compile, &Rules::default(), &["h:lib:1"]).unwrap(), "h:lib:1 z:bad:1 z:new:1 z:deep:1");
    }

    #[test]
    fn two_libraries_with_one_capability_are_refused() {
        let from = published(vec![ComponentRule { module: "h:legacy".into(), capabilities: vec![("h".into(), "modern".into())], ..Default::default() }]);
        assert_eq!(walk(&from, Use::Runtime, &Rules::default(), &["h:legacy:1"]).unwrap(), "h:legacy:1");
        let e = walk(&from, Use::Runtime, &Rules::default(), &["h:legacy:1", "h:modern:1"]).unwrap_err();
        assert!(e.iter().any(|e| e.contains("h:legacy:1 and h:modern:1 both contain h:modern")), "{e:?}");
    }
}
