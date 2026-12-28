//! View binding: a Java class for each layout, with a field for each view that has an id.
//!
//! The text is the same as that of the Android plugin, down to the line breaks, because class files name the lines.

use crate::error::{At, Error, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const ANDROID: &str = "http://schemas.android.com/apk/res/android";
const TOOLS: &str = "http://schemas.android.com/tools";

/// Where the classes of layouts and the ids come from that this module does not have itself.
pub trait Others {
    /// The full name of the binding class that another module or a library has for this layout.
    fn layout(&self, name: &str) -> Result<Option<String>>;
    /// The package whose class R has this id, if it is not the module's own.
    fn id(&self, name: &str) -> Result<Option<String>>;
}

/// A class by its package and its name; a nested one has several.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Class {
    package: String,
    names: Vec<String>,
}

impl Class {
    fn new(package: &str, name: &str) -> Class {
        Class { package: package.into(), names: vec![name.into()] }
    }
    /// As layouts write it: `a.b.Outer$Inner`.
    fn parse(text: &str) -> Class {
        let (package, name) = text.rsplit_once('.').unwrap_or(("", text));
        Class { package: package.into(), names: name.split('$').map(Into::into).collect() }
    }
    fn full(&self) -> String {
        if self.package.is_empty() { self.names.join(".") } else { format!("{}.{}", self.package, self.names.join(".")) }
    }
}

/// A view with an id.
struct Target {
    /// As it stands in the layout, `@+id/title`.
    id: String,
    class: String,
    /// `<include>` of a layout with a class of its own.
    binder: bool,
    /// The view is there only for its fixed place in the order.
    line: u32,
}

struct Layout {
    path: PathBuf,
    /// `layout-land`.
    folder: String,
    merge: bool,
    root: String,
    root_id: Option<String>,
    targets: Vec<Target>,
}

/// The full name of a view, as Android's inflater finds it.
fn qualify(name: &str) -> String {
    match name {
        "View" | "ViewGroup" | "ViewStub" | "TextureView" | "SurfaceView" => format!("android.view.{name}"),
        "WebView" => "android.webkit.WebView".into(),
        n if n.contains('.') => n.into(),
        n => format!("android.widget.{n}"),
    }
}

/// The class for a layout of the module with this namespace.
pub fn full_name(namespace: &str, layout: &str) -> String {
    format!("{namespace}.databinding.{}", class_name(layout))
}

/// `activity_main` as `ActivityMainBinding`.
pub fn class_name(layout: &str) -> String {
    layout.split(['_', '-']).map(first_large).collect::<String>() + "Binding"
}

fn first_large(word: &str) -> String {
    let mut c = word.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// Whether the layout gets a class. The text is searched first because hardly any layout says no.
pub fn wanted(path: &Path) -> Result<bool> {
    let text = std::fs::read_to_string(path).at(path)?;
    if !text.contains("viewBindingIgnore") {
        return Ok(true);
    }
    Ok(!ignored(crate::symbols::xml(path, &text)?.root_element()))
}

fn ignored(root: roxmltree::Node) -> bool {
    root.attribute((TOOLS, "viewBindingIgnore")).is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// `namespace` is that of the class R; None is the module's own.
struct Id {
    android: bool,
    name: String,
}

fn parse_id(path: &Path, line: u32, id: &str) -> Result<Id> {
    let bad = || Error::line(path, line, format!("\"{id}\" is not an id; write @+id/name"));
    let rest = id.strip_prefix('@').ok_or_else(bad)?;
    let rest = rest.strip_prefix('+').unwrap_or(rest);
    let (a, b) = rest.split_once('/').ok_or_else(bad)?;
    let (space, kind, name) = match (a.split_once(':'), b.split_once(':')) {
        (Some((s, k)), _) => (Some(s), k, b),
        (None, Some((s, n))) => (Some(s), a, n),
        _ => (None, a, b),
    };
    if kind != "id" || name.is_empty() || space.is_some_and(|s| s != "android") {
        return Err(bad());
    }
    Ok(Id { android: space.is_some(), name: name.replace('.', "_") })
}

/// `user_name` as `userName`.
fn field(id: &str) -> String {
    let mut out = String::new();
    for (i, part) in id.split(|c: char| !c.is_ascii_alphanumeric()).enumerate() {
        out += &if i == 0 { part.to_string() } else { first_large(part) };
    }
    out
}

const KEYWORDS: &str = " abstract continue for new switch assert default if package synchronized boolean do goto private this break double implements protected throw byte else import public throws case enum instanceof return transient catch extends int short try char final interface static void class finally long strictfp volatile const float native super while _ null true false ";

fn keyword(name: &str) -> bool {
    KEYWORDS.contains(&format!(" {name} "))
}

/// Names in one place, where a second one with the same name gets a line behind it.
#[derive(Default)]
struct Names(HashSet<String>);

impl Names {
    fn add(&mut self, wish: &str) -> String {
        let mut name: String = wish.chars().enumerate().flat_map(|(i, c)| {
            let ok = c.is_alphanumeric() || c == '_' || c == '$';
            let before = (i == 0 && ok && c.is_numeric()).then_some('_');
            before.into_iter().chain([if ok { c } else { '_' }])
        }).collect();
        while keyword(&name) || !self.0.insert(name.clone()) {
            name.push('_');
        }
        name
    }
}

fn read(path: &Path, folder: &str, own: &HashSet<&str>, package: &str, others: &dyn Others) -> Result<Option<Layout>> {
    let text = std::fs::read_to_string(path).at(path)?;
    let doc = crate::symbols::xml(path, &text)?;
    let line = |n: roxmltree::Node| doc.text_pos_at(n.range().start).row;
    let root = doc.root_element();
    if root.tag_name().name() == "layout" {
        return Err(Error::line(path, 1, "a layout for data binding, which Tandoor does not support"));
    }
    if ignored(root) {
        return Ok(None);
    }
    let merge = root.has_tag_name("merge");
    let class = |n: roxmltree::Node| -> Result<String> {
        Ok(match n.tag_name().name() {
            "view" => n.attribute("class").filter(|c| !c.is_empty()).ok_or_else(|| Error::line(path, line(n), "<view> needs the attribute class"))?.to_string(),
            "include" | "fragment" => "android.view.View".into(),
            name => name.into(),
        })
    };
    // The plugin takes the root and everything around an include first; where two ids give one name this order counts.
    let (mut first, mut rest) = (vec![], vec![]);
    for n in root.descendants().filter(|n| n.is_element()) {
        let name = n.tag_name().name();
        let top = if merge { n.parent() == Some(root) } else { n == root };
        if top || name == "include" || n.children().any(|c| c.has_tag_name("include")) {
            if name != "fragment" {
                first.push(n);
            }
        } else if name == "view" || name.contains('.') || name.chars().any(char::is_uppercase) {
            rest.push(n);
        }
    }
    let mut targets: Vec<Target> = vec![];
    for n in first.into_iter().chain(rest) {
        let Some(id) = n.attribute((ANDROID, "id")) else { continue };
        if n.has_tag_name("merge") {
            continue;
        }
        if targets.iter().any(|t| t.id == id) {
            return Err(Error::line(path, line(n), format!("two views have the id {id}")));
        }
        let given = n.attribute((TOOLS, "viewBindingType"));
        let (mut binder, mut of) = (false, qualify(given.unwrap_or(&class(n)?)));
        if n.has_tag_name("include") {
            if given.is_some() {
                return Err(Error::line(path, line(n), "<include> cannot have tools:viewBindingType"));
            }
            let layout = n.attribute("layout").and_then(|l| l.strip_prefix("@layout/")).ok_or_else(|| Error::line(path, line(n), "<include> needs layout=\"@layout/name\""))?;
            let from = if own.contains(layout) { Some(full_name(package, layout)) } else { others.layout(layout)? };
            if let Some(c) = from {
                (binder, of) = (true, c);
            }
        }
        targets.push(Target { id: id.into(), class: of, binder, line: line(n) });
    }
    Ok(Some(Layout { path: path.into(), folder: folder.into(), merge, root: qualify(&class(root)?), root_id: root.attribute((ANDROID, "id")).map(Into::into), targets }))
}

struct Binding {
    name: String,
    class: Class,
    binder: bool,
    /// The class R with the id, and its name there.
    r: Class,
    id: String,
    raw: String,
    present: Vec<String>,
    absent: Vec<String>,
}

enum Root {
    Merge,
    View(Class),
    /// The place in the list of bindings.
    Binding(usize),
}

/// The classes for these layouts as (path below the folder for sources, text). Each file comes with its folder, such as `layout-land`.
pub fn generate(package: &str, files: &[(&str, &Path)], others: &dyn Others) -> Result<Vec<(String, String)>> {
    let mut by: BTreeMap<&str, Vec<(&str, &Path)>> = BTreeMap::new();
    for (folder, path) in files {
        let name = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next()).unwrap_or("");
        if wanted(path)? {
            by.entry(name).or_default().push((folder, path));
        }
    }
    let own: HashSet<&str> = by.keys().copied().collect();
    let mut out = vec![];
    for (name, mut all) in by {
        all.sort();
        let read: Vec<Layout> = all.iter().map(|(folder, path)| read(path, folder, &own, package, others)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
        let class = Class::new(&format!("{package}.databinding"), &class_name(name));
        let (bindings, root) = model(package, &read, others)?;
        let text = write(&class, package, name, &bindings, &root);
        out.push((format!("{}/{}.java", class.package.replace('.', "/"), class.names[0]), text));
    }
    Ok(out)
}

fn model(package: &str, all: &[Layout], others: &dyn Others) -> Result<(Vec<Binding>, Root)> {
    // Of a view that is not the same in all variants only `View` is known.
    let mut targets: Vec<(&Target, &Layout, String)> = vec![];
    for l in all {
        for t in &l.targets {
            match targets.iter_mut().find(|o| o.0.id == t.id) {
                None => targets.push((t, l, t.class.clone())),
                Some(o) if o.0.binder != t.binder => return Err(Error::line(&l.path, t.line, format!("{} is an <include> in one of the variants of this layout, and a view in another one ({})", t.id, o.1.path.display()))),
                Some(o) if o.2 != t.class && t.binder => return Err(Error::line(&l.path, t.line, format!("{} includes another layout than in {}", t.id, o.1.path.display()))),
                Some(o) if o.2 != t.class => o.2 = "android.view.View".into(),
                Some(_) => {}
            }
        }
    }
    // The plugin names them while it sorts them, and that begins by comparing the second with the first.
    let mut order: Vec<usize> = (0..targets.len()).collect();
    if order.len() > 1 {
        order.swap(0, 1);
    }
    let mut used = HashSet::new();
    let mut bindings = vec![];
    for i in order {
        let (t, l, class) = &targets[i];
        let id = parse_id(&l.path, t.line, &t.id)?;
        let wish = field(&id.name);
        let name = std::iter::once(wish.clone()).chain((1..).map(|n| format!("{wish}{n}"))).find(|n| !used.contains(n)).unwrap();
        used.insert(name.clone());
        if keyword(&name) || name.starts_with(|c: char| c.is_ascii_digit()) || name.is_empty() {
            return Err(Error::line(&l.path, t.line, format!("the id {} cannot be the name of a field in Java", t.id)));
        }
        let r = if id.android { "android".to_string() } else { others.id(&id.name)?.unwrap_or_else(|| package.to_string()) };
        let (present, absent): (Vec<_>, Vec<_>) = all.iter().partition(|l| l.targets.iter().any(|o| o.id == t.id));
        let folders = |l: Vec<&Layout>| { let mut l: Vec<String> = l.iter().map(|l| l.folder.clone()).collect(); l.sort(); l };
        bindings.push(Binding { name, class: Class::parse(class), binder: t.binder, r: Class::new(&r, "R"), id: id.name, raw: t.id.clone(), present: folders(present), absent: folders(absent) });
    }
    bindings.sort_by(|a, b| a.name.encode_utf16().cmp(b.name.encode_utf16()));

    let differ = |what: &str| Err(Error::at(&all[1].path, format!("the variants of this layout must agree on {what} (see {})", all[0].path.display())));
    if all.iter().any(|l| l.merge) {
        return if all.iter().all(|l| l.merge) { Ok((bindings, Root::Merge)) } else { differ("having <merge> as their root") };
    }
    if all.iter().any(|l| l.root_id != all[0].root_id) {
        return differ("the id of their root");
    }
    if let Some(i) = all[0].root_id.as_ref().and_then(|id| bindings.iter().position(|b| b.raw == *id)) {
        return Ok((bindings, Root::Binding(i)));
    }
    let same = all.iter().all(|l| l.root == all[0].root);
    Ok((bindings, Root::View(Class::parse(if same { &all[0].root } else { "android.view.View" }))))
}

/// Writes Java as the library JavaPoet does, which the plugin uses: at most 100 characters in a line, broken only where a gap allows it.
struct Java<'a> {
    this: &'a Class,
    /// Simple names to the classes that are imported by them.
    imports: HashMap<String, Class>,
    /// Classes of the same package by their simple names; nothing else may be imported under these.
    near: HashSet<String>,
    first: bool,
    text: String,
    column: usize,
    /// What stands behind a gap that may become a line break: the gap and the indentation after it.
    held: Option<(&'static str, usize, String)>,
    indent: usize,
    fresh: bool,
    /// In a statement: how many lines it has begun.
    statement: Option<usize>,
    javadoc: bool,
}

impl Java<'_> {
    fn put(&mut self, s: &str) {
        let len = s.encode_utf16().count();
        if let Some(h) = &mut self.held {
            if s != "\n" && self.column + len <= 100 {
                h.2.push_str(s);
                self.column += len;
                return;
            }
            let wrap = s != "\n" || self.column > 100;
            self.release(wrap);
        }
        self.text.push_str(s);
        self.column = if s == "\n" { 0 } else { self.column + len };
    }
    fn release(&mut self, wrap: bool) {
        let Some((gap, indent, held)) = self.held.take() else { return };
        if wrap {
            self.text.push('\n');
            self.text.push_str(&"  ".repeat(indent));
            self.column = indent * 2 + held.encode_utf16().count();
        } else {
            self.text.push_str(gap);
        }
        self.text.push_str(&held);
    }
    fn gap(&mut self) {
        self.release(false);
        self.column += 1;
        self.held = Some((" ", self.indent + 2, String::new()));
    }
    fn no_gap(&mut self) {
        if self.column > 0 {
            self.release(false);
            self.held = Some(("", self.indent + 2, String::new()));
        }
    }
    fn emit(&mut self, s: &str) {
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                if self.javadoc && self.fresh {
                    self.put(&"  ".repeat(self.indent));
                    self.put(" *");
                }
                self.put("\n");
                self.fresh = true;
                if let Some(n) = &mut self.statement {
                    if *n == 0 {
                        self.indent += 2;
                    }
                    *n += 1;
                }
            }
            if line.is_empty() {
                continue;
            }
            if self.fresh {
                self.put(&"  ".repeat(self.indent));
                if self.javadoc {
                    self.put(" * ");
                }
            }
            self.put(line);
            self.fresh = false;
        }
    }
    /// A class by the shortest name that means it here.
    fn class(&mut self, c: &Class) {
        let top = &c.names[0];
        let short = c.names.join(".");
        let name = if *top == self.this.names[0] {
            if c.package == self.this.package { short } else { c.full() }
        } else if let Some(i) = self.imports.get(top).filter(|_| !self.first) {
            if i.package == c.package { short } else { c.full() }
        } else if c.package == self.this.package {
            self.near.insert(top.clone());
            short
        } else {
            if self.first && !c.package.is_empty() {
                self.imports.entry(top.clone()).or_insert_with(|| Class::new(&c.package, top));
            }
            c.full()
        };
        self.emit(&name);
    }
    /// `{}` in the text stands for the next class.
    fn with(&mut self, text: &str, classes: &[&Class]) {
        for (i, part) in text.split("{}").enumerate() {
            if i > 0 {
                self.class(classes[i - 1]);
            }
            self.emit(part);
        }
    }
    fn open(&mut self) {
        self.statement = Some(0);
    }
    fn close(&mut self) {
        self.emit(";\n");
        // The line break that ends it counts as one more line, and so its indentation ends here.
        if self.statement.take().is_some_and(|n| n > 0) {
            self.indent -= 2;
        }
    }
    fn say(&mut self, text: &str, classes: &[&Class]) {
        self.open();
        self.with(text, classes);
        self.close();
    }
    fn begin(&mut self, text: &str, classes: &[&Class]) {
        self.with(&format!("{text} {{\n"), classes);
        self.indent += 1;
    }
    fn end(&mut self) {
        self.indent -= 1;
        self.emit("}\n");
    }
    /// A method up to its body: what it gives, its name, and its parameters.
    fn method(&mut self, before: &[&Class], modifiers: &str, gives: Option<&Class>, name: &str, parameters: &[(Option<&Class>, Option<&Class>, &str)]) {
        for a in before {
            self.with("@{}\n", &[a]);
        }
        self.emit(modifiers);
        self.emit(" ");
        if let Some(g) = gives {
            self.class(g);
            self.emit(" ");
        }
        self.emit(name);
        self.emit("(");
        self.no_gap();
        for (i, (note, class, name)) in parameters.iter().enumerate() {
            if i > 0 {
                self.emit(",");
                self.gap();
            }
            if let Some(n) = note {
                self.with("@{} ", &[n]);
            }
            match class {
                Some(c) => self.class(c),
                None => self.emit("boolean"),
            }
            self.emit(" ");
            self.emit(name);
        }
        self.emit(") {\n");
        self.indent += 1;
    }
}

fn write(class: &Class, package: &str, layout: &str, bindings: &[Binding], root: &Root) -> String {
    let mut j = Java { this: class, imports: HashMap::new(), near: HashSet::new(), first: true, text: String::new(), column: 0, held: None, indent: 0, fresh: true, statement: None, javadoc: false };
    // The first time only shows which classes it names.
    body(&mut j, package, layout, bindings, root);
    let near = std::mem::take(&mut j.near);
    let mut imports = std::mem::take(&mut j.imports);
    imports.retain(|n, _| !near.contains(n));
    let mut names: Vec<String> = imports.values().map(Class::full).collect();
    names.sort();
    let mut head = format!("// Generated by view binder compiler. Do not edit!\npackage {};\n\n", class.package);
    for n in names {
        head += &format!("import {n};\n");
    }
    head.push('\n');
    let mut j = Java { this: class, imports, near, first: false, text: head, column: 0, held: None, indent: 0, fresh: true, statement: None, javadoc: false };
    body(&mut j, package, layout, bindings, root);
    j.text
}

fn body(j: &mut Java, package: &str, layout: &str, bindings: &[Binding], root: &Root) {
    let this = j.this.clone();
    let (some, none) = (Class::new("androidx.annotation", "NonNull"), Class::new("androidx.annotation", "Nullable"));
    let (view, group, inflater) = (Class::new("android.view", "View"), Class::new("android.view", "ViewGroup"), Class::new("android.view", "LayoutInflater"));
    let (null, string, over) = (Class::new("java.lang", "NullPointerException"), Class::new("java.lang", "String"), Class::new("java.lang", "Override"));
    let r = Class::new(package, "R");
    let main = match root {
        Root::Merge => &view,
        Root::View(c) => c,
        Root::Binding(i) => &bindings[*i].class,
    };
    let mut fields = Names::default();
    let names: Vec<String> = bindings.iter().map(|b| fields.add(&b.name)).collect();
    let root_field = fields.add("rootView");

    j.with("public final class ", &[]);
    j.emit(&this.names[0]);
    j.with(" implements {} {\n", &[&Class::new("androidx.viewbinding", "ViewBinding")]);
    j.indent += 1;
    j.with("@{}\nprivate final {} ", &[&some, main]);
    j.emit(&format!("{root_field};\n"));
    for b in bindings {
        j.emit("\n");
        if !b.absent.is_empty() {
            let list = |l: &[String]| l.iter().map(|f| format!("  <li>{f}/</li>\n")).collect::<String>();
            j.emit("/**\n");
            j.javadoc = true;
            j.emit(&format!("This binding is not available in all configurations.\n<p>\nPresent:\n<ul>\n{}</ul>\n\nAbsent:\n<ul>\n{}</ul>\n", list(&b.present), list(&b.absent)));
            j.javadoc = false;
            j.emit(" */\n");
        }
        j.with("@{}\npublic final {} ", &[if b.absent.is_empty() { &some } else { &none }, &b.class]);
        j.emit(&format!("{};\n", b.name));
    }

    j.emit("\n");
    let mut parameters = vec![(Some(&some), Some(main), root_field.as_str())];
    parameters.extend(bindings.iter().zip(&names).map(|(b, n)| (Some(if b.absent.is_empty() { &some } else { &none }), Some(&b.class), n.as_str())));
    j.method(&[], "private", None, &this.names[0], &parameters);
    for n in std::iter::once(&root_field).chain(&names) {
        j.say(&format!("this.{n} = {n}"), &[]);
    }
    j.end();

    j.emit("\n");
    j.method(&[&over, &some], "public", Some(main), "getRoot", &[]);
    j.say(&format!("return {root_field}"), &[]);
    j.end();

    j.emit("\n");
    if matches!(root, Root::Merge) {
        j.method(&[&some], "public static", Some(&this), "inflate", &[(Some(&some), Some(&inflater), "inflater"), (Some(&some), Some(&group), "parent")]);
        j.begin("if (parent == null)", &[]);
        j.say("throw new {}(\"parent\")", &[&null]);
        j.end();
        j.say(&format!("inflater.inflate({{}}.layout.{layout}, parent)"), &[&r]);
        j.say("return bind(parent)", &[]);
    } else {
        j.method(&[&some], "public static", Some(&this), "inflate", &[(Some(&some), Some(&inflater), "inflater")]);
        j.say("return inflate(inflater, null, false)", &[]);
        j.end();
        j.emit("\n");
        j.method(&[&some], "public static", Some(&this), "inflate", &[(Some(&some), Some(&inflater), "inflater"), (Some(&none), Some(&group), "parent"), (None, None, "attachToParent")]);
        j.say(&format!("{{}} root = inflater.inflate({{}}.layout.{layout}, parent, false)"), &[&view, &r]);
        j.begin("if (attachToParent)", &[]);
        j.say("parent.addView(root)", &[]);
        j.end();
        j.say("return bind(root)", &[]);
    }
    j.end();

    j.emit("\n");
    let mut locals = Names::default();
    let given = locals.add("rootView");
    j.method(&[&some], "public static", Some(&this), "bind", &[(Some(&some), Some(&view), &given)]);
    let top = if let Root::Binding(i) = root { Some(*i) } else { None };
    if bindings.len() == usize::from(top.is_some()) {
        j.begin(&format!("if ({given} == null)"), &[]);
        j.say(&format!("throw new {{}}(\"{given}\")"), &[&null]);
        j.end();
        j.emit("\n");
    }
    let id = bindings.iter().enumerate().any(|(i, b)| Some(i) != top && b.absent.is_empty()).then(|| {
        j.emit("// The body of this method is generated in a way you would not otherwise write.\n// This is done to optimize the compiled bytecode for size and performance.\n");
        let id = locals.add("id");
        j.say(&format!("int {id}"), &[]);
        j.begin("missingId:", &[]);
        id
    });
    let mut last: Vec<String> = vec![];
    let finder = Class::new("androidx.viewbinding", "ViewBindings");
    for (i, b) in bindings.iter().enumerate() {
        let v = locals.add(&b.name);
        let kind = if b.binder { &view } else { &b.class };
        if Some(i) == top {
            // The view that came in is this one.
            if *kind == view { j.say(&format!("{{}} {v} = {given}"), &[kind]) } else { j.say(&format!("{{}} {v} = ({{}}) {given}"), &[kind, kind]) }
        } else if let Some(id) = &id {
            j.say(&format!("{id} = {{}}.id.{}", b.id), &[&b.r]);
            j.say(&format!("{{}} {v} = {{}}.findChildViewById({given}, {id})"), &[kind, &finder]);
        } else {
            j.say(&format!("{{}} {v} = {{}}.findChildViewById({given}, {{}}.id.{})", b.id), &[kind, &finder, &b.r]);
        }
        if Some(i) != top && b.absent.is_empty() {
            j.begin(&format!("if ({v} == null)"), &[]);
            j.say("break missingId", &[]);
            j.end();
        }
        last.push(if b.binder {
            let n = locals.add(&format!("binding_{}", b.name));
            if b.absent.is_empty() { j.say(&format!("{{}} {n} = {{}}.bind({v})"), &[&b.class, &b.class]) } else { j.say(&format!("{{}} {n} = {v} != null\n? {{}}.bind({v})\n: null"), &[&b.class, &b.class]) }
            n
        } else {
            v
        });
        j.emit("\n");
    }
    j.open();
    j.with("return new {}(", &[&this]);
    if *main == view { j.emit(&given) } else { j.with(&format!("({{}}) {given}"), &[main]) }
    for l in &last {
        j.emit(",");
        j.gap();
        j.emit(l);
    }
    j.emit(")");
    j.close();
    if let Some(id) = id {
        j.end();
        let missing = locals.add("missingId");
        j.say(&format!("{{}} {missing} = {given}.getResources().getResourceName({id})"), &[&string]);
        j.say(&format!("throw new {{}}(\"Missing required view with ID: \".concat({missing}))"), &[&null]);
    }
    j.end();
    j.indent -= 1;
    j.emit("}\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    struct None_;
    impl Others for None_ {
        fn layout(&self, name: &str) -> Result<Option<String>> {
            Ok((name == "bar").then(|| "a.lib.databinding.BarBinding".to_string()).or_else(|| (name == "own_name").then(|| "a.other.Custom".to_string())))
        }
        fn id(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
    }

    #[test]
    fn makes_a_class_for_a_layout_in_two_folders() {
        assert_eq!(class_name("activity_main"), "ActivityMainBinding");
        let d = std::env::temp_dir().join(format!("tandoor-binding-{}", std::process::id()));
        let file = |folder: &str, name: &str, text: &str| {
            std::fs::create_dir_all(d.join(folder)).unwrap();
            let p = d.join(folder).join(name);
            std::fs::write(&p, text).unwrap();
            p
        };
        const N: &str = "xmlns:android=\"http://schemas.android.com/apk/res/android\" xmlns:tools=\"http://schemas.android.com/tools\"";
        let both = file("layout", "row_item.xml", &format!("<LinearLayout {N}><TextView android:id=\"@+id/user_name\"/><include android:id=\"@+id/top\" layout=\"@layout/bar\"/><include android:id=\"@+id/own\" layout=\"@layout/own_name\"/><Button android:id=\"@+id/ok\"/></LinearLayout>"));
        let land = file("layout-land", "row_item.xml", &format!("<LinearLayout {N}><TextView android:id=\"@+id/user_name\"/><include android:id=\"@+id/top\" layout=\"@layout/bar\"/><include android:id=\"@+id/own\" layout=\"@layout/own_name\"/></LinearLayout>"));
        let no = file("layout", "none.xml", &format!("<View {N} tools:viewBindingIgnore=\"true\"/>"));
        let made = generate("a.b", &[("layout", &both), ("layout-land", &land), ("layout", &no)], &None_).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(made.len(), 1);
        let (path, text) = &made[0];
        assert!(path.ends_with("a/b/databinding/RowItemBinding.java"), "{path}");
        assert!(text.contains("public final TextView userName;"), "{text}");
        assert!(text.contains("import a.lib.databinding.BarBinding;") && text.contains("public final BarBinding top;"), "{text}");
        // With `<data class="...">` the class has a name and a package of its own.
        assert!(text.contains("import a.other.Custom;") && text.contains("public final Custom own;"), "{text}");
        // The button is missing in one of the two.
        assert!(text.contains("@Nullable\n  public final Button ok;"), "{text}");
    }
}
