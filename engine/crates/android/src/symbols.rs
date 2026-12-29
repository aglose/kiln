//! Which resources a module or a library declares. Parsing works per file, so the core can keep the result of every
//! file that did not change. The result feeds the R classes and finds resources that are declared twice.

use crate::aapt2::{stem, ResFile};
use crate::error::{At, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// The resource types that have a class in R, in the order Android's build writes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[rustfmt::skip]
pub enum Type {
    Anim, Animator, Array, Attr, Bool, Color, Dimen, Drawable, Font, Fraction, Id, Integer, Interpolator, Layout,
    Menu, Mipmap, Navigation, Plurals, Raw, String, Style, Styleable, Transition, Xml,
}

const NAMES: [(&str, Type); 24] = {
    use Type::*;
    [
        ("anim", Anim), ("animator", Animator), ("array", Array), ("attr", Attr), ("bool", Bool), ("color", Color), ("dimen", Dimen),
        ("drawable", Drawable), ("font", Font), ("fraction", Fraction), ("id", Id), ("integer", Integer), ("interpolator", Interpolator),
        ("layout", Layout), ("menu", Menu), ("mipmap", Mipmap), ("navigation", Navigation), ("plurals", Plurals), ("raw", Raw),
        ("string", String), ("style", Style), ("styleable", Styleable), ("transition", Transition), ("xml", Xml),
    ]
};

impl Type {
    pub fn name(self) -> &'static str {
        NAMES[self as usize].0
    }
    pub fn from_name(name: &str) -> Option<Type> {
        NAMES.iter().find(|n| n.0 == name).map(|n| n.1)
    }
}

/// The name as a Java field: `.`, `-` and `:` become `_`.
pub fn java_name(name: &str) -> String {
    name.replace(['.', '-', ':'], "_")
}

/// What one resource file declares.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileSymbols {
    /// Resources that belong into R: everything except from folders for one language only. Names as written.
    pub symbols: Vec<(Type, String)>,
    /// declare-styleable: name and attributes, `android:` ones included.
    pub styleables: Vec<(String, Vec<String>)>,
    /// Every definition with its line (0 for a whole file), also from language folders, to find duplicates.
    pub definitions: Vec<(Type, String, u32)>,
}

/// Reads one file of a `res` folder.
pub fn parse_file(f: &ResFile) -> Result<FileSymbols> {
    let mut out = FileSymbols::default();
    let in_r = !has_language(&f.folder);
    if f.is_values() {
        let text = std::fs::read_to_string(&f.path).at(&f.path)?;
        parse_values(&f.path, &text, &mut out)?;
        if !in_r {
            (out.symbols, out.styleables) = Default::default();
        }
        return Ok(out);
    }
    let kind = Type::from_name(f.kind()).ok_or_else(|| Error::at(&f.path, "this kind of resource folder is not known"))?;
    out.definitions.push((kind, stem(&f.name).into(), 0));
    if in_r {
        out.symbols.push((kind, stem(&f.name).into()));
        // These may create ids with android:id="@+id/name".
        if matches!(kind, Type::Layout | Type::Menu | Type::Drawable | Type::Xml | Type::Transition | Type::Navigation) && f.name.ends_with(".xml") {
            let text = std::fs::read_to_string(&f.path).at(&f.path)?;
            if text.contains("@+") {
                for node in xml(&f.path, &text)?.descendants() {
                    for a in node.attributes() {
                        if let Some(id) = a.value().strip_prefix("@+id/") {
                            out.symbols.push((Type::Id, id.into()));
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn xml<'a>(path: &Path, text: &'a str) -> Result<roxmltree::Document<'a>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Documents with own entities are common in strings.xml; the parser limits how far they may expand.
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    roxmltree::Document::parse_with_options(text, options).map_err(|e| Error::line(path, e.pos().row, format!("the XML is not valid: {e}")))
}

fn parse_values(path: &Path, text: &str, out: &mut FileSymbols) -> Result<()> {
    let doc = xml(path, text)?;
    let line = |n: roxmltree::Node| doc.text_pos_at(n.range().start).row;
    let root = doc.root_element();
    if !root.has_tag_name("resources") {
        return Err(Error::line(path, line(root), format!("the file must start with <resources>, not <{}>", root.tag_name().name())));
    }
    for n in root.children().filter(|n| n.is_element()) {
        let tag = n.tag_name().name();
        let kind = match tag {
            // They declare nothing new in R.
            "public" | "public-group" | "staging-public-group" | "staging-public-group-final" | "eat-comment" | "skip" | "overlayable"
            | "java-symbol" | "symbol" | "add-resource" | "macro" | "sample" => continue,
            "string-array" | "integer-array" => Type::Array,
            "declare-styleable" => Type::Styleable,
            "styleable" => return Err(Error::line(path, line(n), "use <declare-styleable> instead of <styleable>")),
            "item" => {
                let t = n.attribute("type").ok_or_else(|| Error::line(path, line(n), "<item> needs a type"))?;
                if t == "macro" {
                    continue;
                }
                Type::from_name(t).ok_or_else(|| Error::line(path, line(n), format!("\"{t}\" is not a type of resource")))?
            }
            _ => Type::from_name(tag).ok_or_else(|| Error::line(path, line(n), format!("<{tag}> is not a kind of resource")))?,
        };
        let name_of = |n: roxmltree::Node| {
            let name = n.attribute("name").ok_or_else(|| Error::line(path, line(n), format!("<{}> needs a name", n.tag_name().name())))?;
            check_name(name).map_err(|e| Error::line(path, line(n), e))?;
            Ok::<_, Error>(name.to_string())
        };
        let name = name_of(n)?;
        out.definitions.push((kind, name.clone(), line(n)));
        // enum and flag names of an attribute are ids.
        let mut attr = |n: roxmltree::Node, name: &str| {
            for v in n.children().filter(|v| v.has_tag_name("enum") || v.has_tag_name("flag")) {
                out.symbols.push((Type::Id, name_of(v)?));
            }
            out.symbols.push((Type::Attr, name.into()));
            Ok::<_, Error>(())
        };
        match kind {
            Type::Styleable => {
                let mut children = Vec::new();
                for a in n.children().filter(|a| a.is_element()) {
                    match a.tag_name().name() {
                        "attr" => {}
                        "item" if a.attribute("type") == Some("attr") => {}
                        "eat-comment" | "skip" => continue,
                        t => return Err(Error::line(path, line(a), format!("<{t}> is not allowed in <declare-styleable>, only <attr>"))),
                    }
                    let child = name_of(a)?;
                    if !child.starts_with("android:") {
                        attr(a, &child)?;
                    }
                    children.push(child);
                }
                out.styleables.push((name, children));
            }
            Type::Attr => attr(n, &name)?,
            _ => out.symbols.push((kind, name)),
        }
    }
    Ok(())
}

/// A resource name must become a Java field.
fn check_name(name: &str) -> std::result::Result<(), String> {
    let java = java_name(name);
    let bad = java.chars().find(|c| !(c.is_alphanumeric() || *c == '_' || *c == '$'));
    if let Some(c) = bad {
        return Err(format!("'{c}' is not allowed in the resource name \"{name}\""));
    }
    if java.is_empty() || java.starts_with(|c: char| c.is_numeric()) {
        return Err(format!("the resource name \"{name}\" must start with a letter"));
    }
    Ok(())
}

/// Whether the folder is only for one language, as in `values-nl` or `values-mcc310-en-rUS`.
/// Android's build leaves such folders out of R: what exists only there has no default.
pub fn has_language(folder: &str) -> bool {
    let mut parts = folder.split('-').skip(1).peekable();
    while parts.peek().is_some_and(|p| {
        let p = p.to_ascii_lowercase();
        (p.starts_with("mcc") || p.starts_with("mnc")) && p.len() > 3 && p[3..].bytes().all(|b| b.is_ascii_digit())
    }) {
        parts.next();
    }
    let Some(p) = parts.next() else { return false };
    let lower = p.to_ascii_lowercase();
    lower.starts_with("b+") || ((2..=3).contains(&lower.len()) && lower.bytes().all(|b| b.is_ascii_lowercase()) && lower != "car")
}

/// Finds resources that one source set declares twice for the same configuration. `files` are all files of the set;
/// Android's build allows the same resource again only in another set (flavor, build type, module), where it replaces.
pub fn check_duplicates(files: &[(&ResFile, &FileSymbols)]) -> Result<()> {
    let mut seen: HashMap<(Type, &str, &str), (&PathBuf, u32)> = HashMap::new();
    let mut errors = Vec::new();
    for (f, s) in files {
        let config = f.folder.split_once('-').map_or("", |c| c.1);
        for (kind, name, line) in &s.definitions {
            let place = |(p, l): (&PathBuf, u32)| if l == 0 { p.display().to_string() } else { format!("{}:{l}", p.display()) };
            if let Some(old) = seen.insert((*kind, name, config), (&f.path, *line)) {
                let config = if config.is_empty() { String::new() } else { format!(" for {config}") };
                errors.push(format!("{}: the resource {}/{name}{config} is already declared in {}", place((&f.path, *line)), kind.name(), place(old)));
            }
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(Error::new(errors.join("\n"))) }
}

/// The resources of one package with their ids. Names are Java names.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub values: BTreeMap<Type, BTreeMap<String, u32>>,
    /// Name to (attribute, id), in the order of the array.
    pub styleables: BTreeMap<String, Vec<(String, u32)>>,
}

impl Table {
    /// The resources of a module: the union of its files, with all ids 0.
    pub fn of_files<'a>(files: impl IntoIterator<Item = &'a FileSymbols>) -> Table {
        let mut t = Table::default();
        for f in files {
            for (kind, name) in &f.symbols {
                t.values.entry(*kind).or_default().insert(java_name(name), 0);
            }
            for (name, children) in &f.styleables {
                let list = t.styleables.entry(java_name(name)).or_default();
                for c in children {
                    if !list.iter().any(|(n, _)| n == c) {
                        list.push((c.clone(), 0));
                    }
                }
            }
        }
        t
    }

    /// Reads the R.txt that aapt2 wrote for the app, with the final ids.
    pub fn read(path: &Path) -> Result<Table> {
        Table::parse(path, &std::fs::read_to_string(path).at(path)?, true)
    }

    /// Reads only the names in the R.txt of an AAR. Its numbers mean nothing: some tools write 0 for all of them.
    pub fn read_names(path: &Path) -> Result<Table> {
        Table::parse(path, &std::fs::read_to_string(path).at(path)?, false)
    }

    /// Reads the R.txt of an AAR for its class R: the names, with the attributes of each styleable in their order. The numbers are 0, as they come later.
    pub fn read_library(path: &Path) -> Result<Table> {
        let text = std::fs::read_to_string(path).at(path)?;
        let mut t = Table::parse(path, &text, false)?;
        let mut open: Option<String> = None;
        for line in text.lines() {
            let mut w = line.splitn(4, ' ');
            match (w.next(), w.next(), w.next()) {
                (Some("int[]"), Some("styleable"), Some(n)) => open = Some(java_name(n)),
                (Some("int"), Some("styleable"), Some(n)) => {
                    let n = java_name(n);
                    let of = open.as_ref().and_then(|o| Some((o, n.strip_prefix(o.as_str())?.strip_prefix('_')?)));
                    let (of, child) = of.ok_or_else(|| Error::new(format!("{}: no styleable stands before {n}", path.display())))?;
                    t.styleables.get_mut(of).unwrap().push((child.into(), 0));
                }
                _ => {}
            }
        }
        Ok(t)
    }

    fn parse(path: &Path, text: &str, with_ids: bool) -> Result<Table> {
        let mut t = Table::default();
        // The attributes of a styleable follow it: `int[] styleable A { 0x1, 0x2 }`, `int styleable A_x 0`, …
        let mut open: Option<(String, Vec<u32>)> = None;
        for (i, line) in text.lines().enumerate() {
            let bad = |what: &str| Error::line(path, i as u32 + 1, format!("{what}: {line}"));
            let mut w = line.splitn(4, ' ');
            let (Some(java), Some(kind), Some(name), Some(value)) = (w.next(), w.next(), w.next(), w.next()) else {
                if line.trim().is_empty() {
                    continue;
                }
                return Err(bad("this line is not \"int <type> <name> <value>\""));
            };
            let number = |s: &str| {
                let s = s.trim();
                s.strip_prefix("0x").map_or_else(|| s.parse(), |h| u32::from_str_radix(h, 16)).map_err(|_| bad(&format!("\"{s}\" is not a number")))
            };
            let kind = match Type::from_name(kind) {
                Some(k) => k,
                None if kind == "macro" => continue, // has no class in R
                None => return Err(bad(&format!("\"{kind}\" is not a type of resource"))),
            };
            match (java, kind) {
                ("int[]", Type::Styleable) if !with_ids => {
                    t.styleables.insert(java_name(name), Vec::new());
                }
                ("int", Type::Styleable) if !with_ids => {}
                ("int", _) if !with_ids => {
                    t.values.entry(kind).or_default().insert(java_name(name), 0);
                }
                ("int[]", Type::Styleable) => {
                    let list = value.trim().strip_prefix('{').and_then(|v| v.strip_suffix('}')).ok_or_else(|| bad("the list is not closed"))?;
                    let ids = list.split(',').filter(|v| !v.trim().is_empty()).map(number).collect::<Result<Vec<_>>>()?;
                    t.styleables.insert(java_name(name), Vec::with_capacity(ids.len()));
                    open = Some((java_name(name), ids));
                }
                ("int", Type::Styleable) => {
                    let index = number(value)? as usize;
                    let (parent, ids) = open.as_ref().ok_or_else(|| bad("there is no styleable before this index"))?;
                    let child = java_name(name);
                    let child = child.strip_prefix(parent.as_str()).and_then(|c| c.strip_prefix('_'));
                    let child = child.ok_or_else(|| bad(&format!("this index does not belong to the styleable {parent} before it")))?;
                    let list = t.styleables.get_mut(parent).unwrap();
                    if index != list.len() || index >= ids.len() {
                        return Err(bad("the index is out of order"));
                    }
                    list.push((child.into(), ids[index]));
                }
                ("int", _) => {
                    t.values.entry(kind).or_default().insert(java_name(name), number(value)?);
                }
                _ => return Err(bad(&format!("\"{java}\" is not known here"))),
            }
        }
        Ok(t)
    }

    /// Adds what another table of the same package has.
    pub fn merge(&mut self, other: &Table) {
        for (k, m) in &other.values {
            self.values.entry(*k).or_default().extend(m.iter().map(|(n, v)| (n.clone(), *v)));
        }
        for (n, c) in &other.styleables {
            self.styleables.entry(n.clone()).or_insert_with(|| c.clone());
        }
    }

    /// Adds what another table has and this one has not: the resources of an app, for a feature of it.
    pub fn fill_from(&mut self, weaker: &Table) {
        for (k, m) in &weaker.values {
            let mine = self.values.entry(*k).or_default();
            for (n, v) in m {
                mine.entry(n.clone()).or_insert(*v);
            }
        }
        for (n, c) in &weaker.styleables {
            self.styleables.entry(n.clone()).or_insert_with(|| c.clone());
        }
    }

    /// The final ids for the names in this table: what a library sees of the app's resources.
    /// A name that the app does not have is left out, as Gradle does.
    pub fn with_ids_of(&self, app: &Table) -> Table {
        let mut t = Table::default();
        for (k, names) in &self.values {
            let Some(ids) = app.values.get(k) else { continue };
            let m: BTreeMap<_, _> = names.keys().filter_map(|n| ids.get_key_value(n)).map(|(n, v)| (n.clone(), *v)).collect();
            if !m.is_empty() {
                t.values.insert(*k, m);
            }
        }
        t.styleables = self.styleables.keys().filter_map(|n| app.styleables.get_key_value(n)).map(|(n, c)| (n.clone(), c.clone())).collect();
        t
    }

    /// All names of these tables with the numbers that Android's build gives them for unit tests without linked resources: per type from 1 on,
    /// in the order of the names. A styleable has the attributes of all tables, by name. Those of the platform stay 0, so the class asks `android.R`.
    pub fn numbered<'a>(tables: impl IntoIterator<Item = &'a Table>) -> Table {
        let mut out = Table::default();
        let mut children: BTreeMap<&str, std::collections::BTreeSet<String>> = BTreeMap::new();
        for t in tables {
            for (k, names) in &t.values {
                out.values.entry(*k).or_default().extend(names.keys().map(|n| (n.clone(), 0)));
            }
            for (n, c) in &t.styleables {
                children.entry(n).or_default().extend(c.iter().map(|c| java_name(&c.0)));
            }
        }
        for (k, names) in &mut out.values {
            for (i, v) in names.values_mut().enumerate() {
                *v = 0x7f << 24 | (*k as u32 + 1) << 16 | (i as u32 + 1);
            }
        }
        let attrs = out.values.get(&Type::Attr);
        out.styleables = children.into_iter().map(|(n, c)| {
            let id = |c: &String| if c.starts_with("android_") { 0 } else { attrs.and_then(|a| a.get(c)).copied().unwrap_or(0) };
            (n.to_string(), c.into_iter().map(|c| { let v = id(&c); (c, v) }).collect())
        }).collect();
        out
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.styleables.is_empty()
    }

    /// Writes the table as R.txt, which AARs and other tools read.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (kind, name) in NAMES.map(|(n, k)| (k, n)) {
            for (n, v) in self.values.get(&kind).into_iter().flatten() {
                let _ = writeln!(out, "int {name} {n} {v:#x}");
            }
            if kind == Type::Styleable {
                for (n, children) in &self.styleables {
                    let ids: Vec<String> = children.iter().map(|c| format!("{:#x}", c.1)).collect();
                    let _ = writeln!(out, "int[] styleable {n} {{ {} }}", ids.join(", "));
                    for (i, (c, _)) in children.iter().enumerate() {
                        let _ = writeln!(out, "int styleable {n}_{} {i}", java_name(c));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(text: &str) -> Result<FileSymbols> {
        let mut out = FileSymbols::default();
        parse_values(Path::new("values/a.xml"), text, &mut out).map(|_| out)
    }

    #[test]
    fn numbers_names_as_unit_tests_see_them() {
        let one = Table::of_files([&values(r#"<resources><color name="b"/><string name="x"/><declare-styleable name="View"><attr name="size"/><attr name="android:text"/></declare-styleable></resources>"#).unwrap()]);
        let two = Table::of_files([&values(r#"<resources><color name="a"/><declare-styleable name="View"><attr name="gap"/></declare-styleable></resources>"#).unwrap()]);
        let t = Table::numbered([&one, &two]);
        assert_eq!(t.values[&Type::Color], [("a".to_string(), 0x7f060001), ("b".into(), 0x7f060002)].into());
        assert_eq!(t.values[&Type::String]["x"], 0x7f140001);
        assert_eq!(t.styleables["View"], [("android_text".to_string(), 0), ("gap".into(), 0x7f040001), ("size".into(), 0x7f040002)]);
    }

    #[test]
    fn reads_values() {
        let f = values(
            r#"<!DOCTYPE resources [<!ENTITY app "Tandoor">]>
<resources xmlns:tools="http://schemas.android.com/tools">
  <string name="a.b">&app;</string>
  <item type="id" name="x"/>
  <integer-array name="n"><item>1</item></integer-array>
  <attr name="mode"><enum name="on" value="1"/><flag name="off" value="2"/></attr>
  <declare-styleable name="View"><attr name="android:text"/><attr name="size" format="dimension"/><eat-comment/></declare-styleable>
  <public type="string" name="a"/>
</resources>"#,
        )
        .unwrap();
        let t = Table::of_files([&f]);
        assert_eq!(
            t.to_text(),
            "int array n 0x0\nint attr mode 0x0\nint attr size 0x0\nint id off 0x0\nint id on 0x0\nint id x 0x0\nint string a_b 0x0\n\
             int[] styleable View { 0x0, 0x0 }\nint styleable View_android_text 0\nint styleable View_size 1\n"
        );
    }

    #[test]
    fn errors_name_the_line() {
        for (text, want) in [
            ("<resources>\n<strin name=\"a\"/></resources>", "values/a.xml:2: <strin> is not a kind of resource"),
            ("<resources>\n\n<string/></resources>", "values/a.xml:3: <string> needs a name"),
            ("<resources><string name=\"a b\"/></resources>", "values/a.xml:1: ' ' is not allowed in the resource name \"a b\""),
            ("<layout/>", "values/a.xml:1: the file must start with <resources>, not <layout>"),
        ] {
            assert_eq!(values(text).unwrap_err().0, want);
        }
        assert!(values("<resources>\n<a></b></resources>").unwrap_err().0.starts_with("values/a.xml:2: the XML is not valid"));
    }

    #[test]
    fn finds_duplicates_in_one_set() {
        let f = |folder: &str, name: &str| ResFile { path: format!("res/{folder}/{name}").into(), folder: folder.into(), name: name.into() };
        let s = |line| FileSymbols { definitions: vec![(Type::String, "a".into(), line)], ..Default::default() };
        let (a, b, c) = (f("values", "a.xml"), f("values", "b.xml"), f("values-nl", "a.xml"));
        assert!(check_duplicates(&[(&a, &s(1)), (&c, &s(1))]).is_ok());
        let e = check_duplicates(&[(&a, &s(1)), (&b, &s(4))]).unwrap_err();
        assert_eq!(e.0, "res/values/b.xml:4: the resource string/a is already declared in res/values/a.xml:1");
    }

    #[test]
    fn language_folders() {
        for f in ["values-nl", "values-en-rUS", "values-mcc310-en", "values-b+sr+Latn", "values-fil-night"] {
            assert!(has_language(f), "{f}");
        }
        for f in ["values", "values-night", "values-v21", "values-car", "values-sw600dp", "values-land", "values-mcc310"] {
            assert!(!has_language(f), "{f}");
        }
    }

    #[test]
    fn r_txt() {
        let p = Path::new("R.txt");
        let text = "int attr x 0x7f010000\nint[] styleable A { 0x7f010000, 0x01010001 }\nint styleable A_x 0\nint styleable A_android_y 1\n";
        let app = Table::parse(p, text, true).unwrap();
        assert_eq!(app.styleables["A"], [("x".to_string(), 0x7f010000), ("android_y".to_string(), 0x01010001)]);
        let lib = Table::parse(p, "int attr x 0x0\nint attr gone 0x0\nint[] styleable A { 0 }\nint styleable A_x 0\nint styleable A_y 0\n", false).unwrap();
        assert_eq!(lib.with_ids_of(&app), app);
        assert_eq!(Table::parse(p, "int attr x\n", true).unwrap_err().0, "R.txt:1: this line is not \"int <type> <name> <value>\": int attr x");
        assert!(Table::parse(p, "int styleable A_x 0\n", true).is_err());
    }

    /// The R.txt of some AARs says 0 for every number, so only its names and their order can be used.
    #[test]
    fn reads_a_library_without_numbers() {
        let d = std::env::temp_dir().join(format!("tandoor-symbols-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("R.txt");
        std::fs::write(&p, "int attr b 0x0\nint[] styleable A { 0x0, 0x0 }\nint styleable A_b 0\nint styleable A_android_a 0\n").unwrap();
        let t = Table::read_library(&p).unwrap();
        assert_eq!(t.styleables["A"], [("b".to_string(), 0), ("android_a".to_string(), 0)]);
        assert!(Table::read(&p).is_err());
        std::fs::write(&p, "int[] styleable A { 0x0 }\nint styleable C_b 0\n").unwrap();
        assert!(Table::read_library(&p).unwrap_err().0.ends_with("no styleable stands before C_b"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
