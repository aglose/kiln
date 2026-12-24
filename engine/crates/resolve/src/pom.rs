//! Maven's metadata, `.pom` files, read as Gradle reads them. That is not always how Maven does.
use crate::model::*;
use std::{collections::HashMap, sync::Arc};

pub const MARKERS: [&str; 2] = ["do_not_remove: published-with-gradle-metadata", "do-not-remove: published-with-gradle-metadata"];
/// Says that a `.module` file is beside this one, which knows more.
pub fn has_module(text: &str) -> bool { text.match_indices("<!--").any(|(i, _)| { let r = &text[i..]; let c = &r[..r.find("-->").unwrap_or(r.len())]; MARKERS.iter().any(|m| c.contains(m)) }) }

type Props = HashMap<String, String>;
/// Group, name, type, classifier.
type Key = (String, String, String, Option<String>);
/// Keeps the place of the first entry and the value of the last.
#[derive(Clone, Default)] pub struct Ordered { list: Vec<(Key, Entry)>, at: HashMap<Key, usize> }
impl Ordered {
    fn put(&mut self, k: Key, e: Entry) { match self.at.get(&k) { Some(&i) => self.list[i].1 = e, None => { self.at.insert(k.clone(), self.list.len()); self.list.push((k, e)); } } }
    fn get(&self, k: &Key) -> Option<&Entry> { self.at.get(k).map(|&i| &self.list[i].1) }
}
#[derive(Clone, Default)] struct Entry { version: Option<String>, scope: Option<String>, optional: bool, exclude: Vec<Id> }
/// A file with all its parents and imports taken in.
pub struct Pom { pub group: String, pub name: String, pub version: String, props: Props, deps: Ordered, managed: Ordered, packaging: String, moved: Option<(String, String, String)> }
/// Gives the text of another POM by group, name and version.
pub type Get<'a> = &'a dyn Fn(&str, &str, &str) -> Result<Arc<str>, String>;

type Node<'a> = roxmltree::Node<'a, 'a>;
fn child<'a>(n: Node<'a>, name: &str) -> Option<Node<'a>> { n.children().find(|c| c.is_element() && c.tag_name().name() == name) }
fn all<'a>(n: Option<Node<'a>>, name: &'static str) -> impl Iterator<Item = Node<'a>> { n.into_iter().flat_map(|n| n.children()).filter(move |c| c.is_element() && c.tag_name().name() == name) }
fn text(n: Node) -> String { n.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect::<String>().trim().to_string() }
fn get(n: Node, name: &str) -> Option<String> { child(n, name).map(text) }
fn fill(s: &str, p: &Props) -> String {
    fn go(s: &str, p: &Props, deep: u32) -> String {
        let mut o = String::with_capacity(s.len()); let mut r = s;
        while let Some(i) = r.find("${") { let Some(e) = r[i..].find('}') else { break }; o.push_str(&r[..i]); match p.get(&r[i + 2..i + e]) { Some(v) if deep < 20 => o.push_str(&go(v, p, deep + 1)), _ => o.push_str(&r[i..=i + e]) } r = &r[i + e + 1..]; }
        o.push_str(r); o
    }
    if s.contains("${") { go(s, p, 0).trim().into() } else { s.into() }
}
/// `&copy;` and its like are not known in XML, but some POMs have them.
fn known_entities(t: &str) -> String {
    let mut o = String::with_capacity(t.len()); let mut r = t;
    while let Some(i) = r.find('&') { o.push_str(&r[..i]); r = &r[i..]; let e = r.find(';').filter(|e| *e < 12); match e.map(|e| &r[1..e]) { Some("amp" | "lt" | "gt" | "quot" | "apos") => { o.push('&'); r = &r[1..]; } Some(n) if n.starts_with('#') => { o.push('&'); r = &r[1..]; } Some(n) if n.chars().all(char::is_alphanumeric) => { o.push(' '); r = &r[n.len() + 2..]; } _ => { o.push_str("&amp;"); r = &r[1..]; } } }
    o.push_str(r); o
}

/// The name of a library and its licences, each with its name and address. Nothing if the POM names none itself.
pub fn licences(t: &str) -> Option<(String, Vec<(String, String)>)> {
    let t = known_entities(t.trim_start_matches('\u{feff}')); let doc = roxmltree::Document::parse_with_options(&t, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }).ok()?; let root = doc.root_element();
    let l: Vec<(String, String)> = child(root, "licenses")?.children().filter(|c| c.tag_name().name() == "license").map(|c| (get(c, "name").unwrap_or_default(), get(c, "url").unwrap_or_default())).collect(); (!l.is_empty()).then(|| (get(root, "name").unwrap_or_default(), l))
}
impl Pom {
    pub fn read(t: &str, get: Get) -> Result<Pom, String> { Pom::with(t, &Props::new(), get, 0) }
    fn with(t: &str, from_child: &Props, fetch: Get, deep: u32) -> Result<Pom, String> {
        if deep > 40 { return Err("its parents or imports go in a circle".into()); }
        let t = t.trim_start_matches('\u{feff}').trim_start(); let fixed; let opt = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
        let doc = match roxmltree::Document::parse_with_options(t, opt) { Ok(d) => d, Err(_) => { fixed = known_entities(t); roxmltree::Document::parse_with_options(&fixed, opt).map_err(|e| e.to_string())? } };
        let root = doc.root_element(); if !matches!(root.tag_name().name(), "project" | "model") { return Err("not a POM".into()); }
        let own: Vec<(String, String)> = child(root, "properties").into_iter().flat_map(|p| p.children().filter(|c| c.is_element())).map(|c| (c.tag_name().name().to_string(), text(c))).collect();
        // Up to the parent goes what the child says, and what is here only adds to it. For this file itself it is the same: the child wins.
        let mut handed = from_child.clone(); for (k, v) in &own { handed.insert(k.clone(), v.clone()); }
        let mut e = from_child.clone(); let parent = child(root, "parent");
        for x in ["groupId", "artifactId", "version"] { if let Some(v) = parent.map_or_else(|| get(root, x), |p| get(p, x)) { for k in ["parent.", "project.parent."] { e.entry(format!("{k}{x}")).or_insert_with(|| v.clone()); } } }
        for (k, v) in &own { e.entry(k.clone()).or_insert_with(|| v.clone()); }
        // Of the profiles only those that are on when nothing is said.
        fn when<'a>(p: Node<'a>, x: &str) -> Option<Node<'a>> { child(p, "activation").and_then(|a| child(a, x)) } let all_profiles: Vec<Node> = all(child(root, "profiles"), "profile").collect();
        let mut profiles: Vec<Node> = vec![]; for p in &all_profiles { if when(*p, "property").and_then(|x| get(x, "name")).is_some_and(|n| n.starts_with('!')) { profiles.push(*p); } }
        if profiles.is_empty() { for p in &all_profiles { if when(*p, "activeByDefault").map(text).is_some_and(|v| v == "true") { profiles.push(*p); } } }
        for p in &profiles { for c in child(*p, "properties").into_iter().flat_map(|p| p.children()).filter(|c| c.is_element()) { e.insert(c.tag_name().name().into(), text(c)); } }
        let gav = |e: &mut Props| { let mut l = vec![]; for x in ["groupId", "artifactId", "version"] { let v = get(root, x).or_else(|| parent.and_then(|p| get(p, x))).map(|v| fill(&v, e)).unwrap_or_default(); for k in ["project.", "pom.", ""] { e.insert(format!("{k}{x}"), v.clone()); } l.push(v); } l }; let mut id = gav(&mut e);
        let (mut deps, mut managed) = (Ordered::default(), Ordered::default()); let mut above = Ordered::default(); let mut packaging = None;
        if let Some(p) = parent { let l: Vec<String> = ["groupId", "artifactId", "version"].iter().map(|x| get(p, x).map(|v| fill(&v, &e)).unwrap_or_default()).collect(); if l != id { let up = Pom::with(&*fetch(&l[0], &l[1], &l[2])?, &handed, fetch, deep + 1)?; for (k, v) in up.props { e.entry(k).or_insert(v); } id = gav(&mut e); above = up.deps; managed = up.managed; } }
        if let Some(p) = get(root, "packaging") { packaging = Some(fill(&p, &e)); }
        let entry = |d: Node| -> (Key, Entry) {
            let f = |x: &str| get(d, x).map(|v| fill(&v, &e)).filter(|v| !v.is_empty()); let any = |x: Option<String>| -> Text { x.filter(|x| !x.is_empty()).unwrap_or_else(|| "*".into()).into() };
            ((f("groupId").unwrap_or_default(), f("artifactId").unwrap_or_default(), f("type").unwrap_or_else(|| "jar".into()), f("classifier")), Entry { version: f("version"), scope: f("scope"), optional: f("optional").is_some_and(|o| o.eq_ignore_ascii_case("true")), exclude: all(child(d, "exclusions"), "exclusion").map(|x| (any(get(x, "groupId").map(|v| fill(&v, &e))), any(get(x, "artifactId").map(|v| fill(&v, &e))))).collect() })
        };
        let of_management = |n: Node| -> Vec<(Key, Entry)> { all(child(n, "dependencyManagement").and_then(|m| child(m, "dependencies")), "dependency").map(entry).collect() };
        let own_managed: Vec<(Key, Entry)> = std::iter::once(root).chain(profiles.iter().copied()).flat_map(of_management).collect();
        let mut imported = Ordered::default(); for (k, x) in own_managed.iter().filter(|x| x.1.scope.as_deref() == Some("import")) { let b = Pom::with(&*fetch(&k.0, &k.1, x.version.as_deref().unwrap_or(""))?, &Props::new(), fetch, deep + 1)?; for (k, x) in b.managed.list { if imported.get(&k).is_none() { imported.put(k, x); } } }
        for (k, x) in imported.list { managed.put(k, x); } for (k, x) in own_managed { if x.scope.as_deref() != Some("import") { managed.put(k, x); } }
        for d in all(child(root, "dependencies"), "dependency") { let (k, x) = entry(d); deps.put(k, x); }
        for (k, x) in above.list { if deps.get(&k).is_none() { deps.put(k, x); } } for p in &profiles { for d in all(child(*p, "dependencies"), "dependency") { let (k, x) = entry(d); deps.put(k, x); } }
        let moved = child(root, "distributionManagement").and_then(|d| child(d, "relocation")).map(|r| { let f = |x: &str, own: &String| get(r, x).map(|v| fill(&v, &e)).unwrap_or_else(|| own.clone()); (f("groupId", &id[0]), f("artifactId", &id[1]), f("version", &id[2])) });
        let version = id.pop().unwrap(); let name = id.pop().unwrap(); let group = id.pop().unwrap(); Ok(Pom { group, name, version, props: e, deps, managed, packaging: packaging.unwrap_or_else(|| "jar".into()), moved })
    }
    pub fn component(&self, get: Get, from: usize) -> Result<Component, String> {
        let mut files = match self.packaging.as_str() { "pom" => Files::Maybe, "jar" | "multi-release-jar" | "ejb" | "bundle" | "maven-plugin" | "eclipse-plugin" => Files::Packaging("jar".into()), p if p.contains("${") => Files::Packaging("jar".into()), p => Files::Packaging(p.into()) };
        let mut managed = &self.managed; let target; let (mut compile, mut runtime) = (vec![], vec![]);
        match &self.moved {
            Some((g, n, v)) if (g, n) != (&self.group, &self.name) => { let d = Dep { group: g.as_str().into(), name: n.as_str().into(), version: Want::of(v), ..Default::default() }; compile.push(d.clone()); runtime.push(d); files = Files::None; static NONE: std::sync::OnceLock<Ordered> = std::sync::OnceLock::new(); managed = NONE.get_or_init(Default::default); }
            Some((g, n, v)) if *v != self.version => { target = Pom::read(&*get(g, n, v)?, get)?; self.split(&target.deps, &mut compile, &mut runtime); managed = &target.managed; files = Files::None; }
            _ => self.split(&self.deps, &mut compile, &mut runtime),
        }
        let a = |l: &[(&str, &str)]| l.iter().map(|(k, v)| (Text::from(*k), Text::from(*v))).collect::<Vec<_>>(); let mut variants = vec![];
        for (name, usage, deps) in [("compile", "java-api", compile), ("runtime", "java-runtime", runtime)] { variants.push(Variant { name: name.into(), attributes: a(&[(USAGE, usage), (ELEMENTS, "jar"), (CATEGORY, "library")]), capabilities: vec![], deps, files: files.clone(), elsewhere: false, exclude: vec![] }); }
        // Only when it is used as a platform do the managed versions say something to others.
        let l: Vec<Dep> = managed.list.iter().map(|(k, x)| Dep { group: k.0.as_str().into(), name: k.1.as_str().into(), version: Want::of(&version(x.version.as_deref())), constraint: true, exclude: x.exclude.clone(), ..Default::default() }).collect();
        for (category, force) in [("platform", false), ("enforced-platform", true)] { for (name, usage) in [("compile", "java-api"), ("runtime", "java-runtime")] { variants.push(Variant { name: format!("{category}-{name}").into(), attributes: a(&[(USAGE, usage), (CATEGORY, category)]), capabilities: vec![], deps: l.iter().cloned().map(|mut d| { d.force = force; d }).collect(), files: Files::None, elsewhere: false, exclude: vec![] }); } }
        if l.is_empty() && self.packaging != "pom" { variants.truncate(2); }
        Ok(Component { variants, from })
    }
    fn split(&self, deps: &Ordered, compile: &mut Vec<Dep>, runtime: &mut Vec<Dep>) {
        for (k, x) in &deps.list {
            let m = self.managed.get(k); if x.optional || (k.0 == self.group && k.1 == self.name) { continue; }
            let scope = x.scope.as_deref().or(m.and_then(|m| m.scope.as_deref())).unwrap_or("compile"); let both = match scope { "runtime" => false, "provided" | "test" | "system" | "import" => continue, _ => true };
            let v = version(x.version.as_deref().or(m.and_then(|m| m.version.as_deref()))); let exclude = if x.exclude.is_empty() { m.map(|m| m.exclude.clone()).unwrap_or_default() } else { x.exclude.clone() };
            let files = if k.2 == "jar" && k.3.is_none() { vec![] } else {
                let (extension, classifier) = match k.2.as_str() { "test-jar" => ("jar", Some("tests")), "ejb-client" => ("jar", Some("client")), "ejb" | "bundle" | "maven-plugin" | "eclipse-plugin" => ("jar", None), t => (t, None) };
                vec![Named { name: k.1.as_str().into(), extension: extension.into(), kind: k.2.as_str().into(), classifier: k.3.as_deref().or(classifier).map(Into::into) }] };
            let d = Dep { group: k.0.as_str().into(), name: k.1.as_str().into(), version: Want::of(&v), exclude, files, ..Default::default() }; if both { compile.push(d.clone()); } runtime.push(d);
        }
    }
}
fn version(v: Option<&str>) -> String { match v.unwrap_or("") { "LATEST" => "latest.integration".into(), "RELEASE" => "latest.release".into(), v => v.into() } }

#[cfg(test)]
mod tests {
    use super::*;
    fn read(t: &str, others: &[(&str, &str)]) -> Component { let get = |g: &str, n: &str, v: &str| others.iter().find(|x| x.0 == format!("{g}:{n}:{v}")).map(|x| Arc::from(x.1)).ok_or_else(|| format!("no {g}:{n}:{v}")); Pom::read(t, &get).unwrap().component(&get, 0).unwrap() }
    fn deps(c: &Component, v: &str) -> Vec<String> { c.variants.iter().find(|x| &*x.name == v).unwrap().deps.iter().map(|d| format!("{}:{}:{}", d.group, d.name, d.version.requires)).collect() }
    #[test] fn multi_release_jar() {
        let c = read("<project><groupId>g</groupId><artifactId>x</artifactId><version>1</version><packaging>multi-release-jar</packaging></project>", &[]);
        assert!(matches!(&c.variants[0].files, Files::Packaging(p) if &**p == "jar"));
    }
    #[test] fn parents_imports_scopes() {
        let p = "<project><groupId>g</groupId><artifactId>p</artifactId><version>9</version><packaging>pom</packaging><properties><x>1</x><y>1</y></properties><dependencyManagement><dependencies><dependency><groupId>a</groupId><artifactId>a</artifactId><version>${x}</version></dependency><dependency><groupId>i</groupId><artifactId>bom</artifactId><version>3</version><scope>import</scope><type>pom</type></dependency></dependencies></dependencyManagement><dependencies><dependency><groupId>${project.groupId}</groupId><artifactId>last</artifactId><version>${project.version}</version></dependency></dependencies></project>";
        let bom = "<project><groupId>i</groupId><artifactId>bom</artifactId><version>3</version><dependencyManagement><dependencies><dependency><groupId>b</groupId><artifactId>b</artifactId><version>${project.version}.5</version><scope>runtime</scope></dependency></dependencies></dependencyManagement></project>";
        let c = read("\u{feff}<?xml version='1.0'?><project xmlns='http://maven.apache.org/POM/4.0.0'><name>&copy; x</name><parent><groupId>g</groupId><artifactId>p</artifactId><version>9</version></parent><artifactId>c</artifactId><packaging>aar</packaging><properties><x>2</x></properties><dependencies><dependency><groupId>b</groupId><artifactId>b</artifactId></dependency><dependency><groupId>a</groupId><artifactId>a</artifactId></dependency><dependency><groupId>t</groupId><artifactId>t</artifactId><version>1</version><scope>test</scope></dependency><dependency><groupId>o</groupId><artifactId>o</artifactId><version>1</version><optional> true </optional></dependency><dependency><groupId>x</groupId><artifactId>x</artifactId><version>1</version><type>aar</type><exclusions><exclusion><groupId>z</groupId></exclusion></exclusions></dependency></dependencies></project>", &[("g:p:9", p), ("i:bom:3", bom)]);
        // The child's `x` counts in the parent, and what the parent depends on is about the parent.
        assert_eq!(deps(&c, "compile"), ["a:a:2", "x:x:1", "g:last:9"]); assert_eq!(deps(&c, "runtime"), ["b:b:3.5", "a:a:2", "x:x:1", "g:last:9"]); let v = &c.variants[0]; assert_eq!(v.files, Files::Packaging("aar".into())); assert_eq!(&*v.deps[1].files[0].extension, "aar"); assert_eq!(v.deps[1].exclude, [("z".into(), "*".into())]);
        let b = read(bom, &[]); assert_eq!(deps(&b, "platform-compile"), ["b:b:3.5"]); assert!(b.variants.iter().find(|v| &*v.name == "platform-compile").unwrap().deps[0].constraint);
    }
    #[test] fn a_library_that_moved() {
        let c = read("<project><groupId>a</groupId><artifactId>a</artifactId><version>1</version><distributionManagement><relocation><groupId>b</groupId></relocation></distributionManagement></project>", &[]); assert_eq!(deps(&c, "compile"), ["b:a:1"]); assert_eq!(c.variants[0].files, Files::None);
        assert!(has_module("<project><!-- do_not_remove: published-with-gradle-metadata --></project>") && !has_module("<project/>"));
    }
}
