//! Runs the scenario files of XDL's reference implementation that fall in Tandoor's subset
//! (see `tests/scenarios/NOTICE`).

use tandoor_xdl::diag::Diag;
use tandoor_xdl::eval::{check, literal, By, Item, Merge, Rec, Rules, Val};
use tandoor_xdl::schema::{Schema, Ty};
use tandoor_xdl::syntax::{parse, Document, Kind, Span, Value};
use serde_json::Value as Json;
use std::fmt::Write;

fn cases(kind: &str) -> Vec<Json> {
    let all: Json = serde_json::from_str(include_str!("scenarios/all.json")).unwrap();
    all.as_array().unwrap().iter().filter(|c| c["kind"] == kind).cloned().collect()
}

fn text<'a>(c: &'a Json, key: &str) -> &'a str {
    c[key].as_str().unwrap_or("")
}

/// Runs every case and reports all that differ, so that one run shows the whole picture.
fn run(kind: &str, listed: bool, f: impl Fn(&Json) -> Result<(), String>) {
    let all = cases(kind);
    let known: Json = serde_json::from_str(include_str!("scenarios/different.json")).unwrap();
    let (mut bad, mut different) = (vec![], 0);
    for c in &all {
        let name = format!("{} | {}", text(c, "file"), text(c, "name"));
        let listed = listed && known.get(&name).is_some();
        match f(c) {
            Err(_) if listed => different += 1,
            Ok(()) if listed => bad.push(format!("== {name}\nis listed as different, but is the same")),
            Err(e) => bad.push(format!("== {name}\n{e}")),
            Ok(()) => {}
        }
    }
    println!("{kind}: {} scenarios, {} the same, {different} different for a listed reason", all.len(), all.len() - bad.len() - different);
    assert!(bad.is_empty(), "{} of {} {kind} scenarios differ\n{}", bad.len(), all.len(), bad.join("\n"));
}

fn same(what: &str, want: &str, got: &str) -> Result<(), String> {
    if want.trim_end() == got.trim_end() { Ok(()) } else { Err(format!("--- want {what}\n{}\n--- got\n{}\n", want.trim_end(), got.trim_end())) }
}

fn lines(errors: &[Diag]) -> String {
    let mut all: Vec<_> = errors.iter().collect();
    all.sort_by_key(|d| (d.line, d.column, &d.message));
    all.iter().map(|d| format!("{}:{}:{}:{}\n", d.file, d.line, d.column, d.message)).collect()
}

#[test]
fn syntax() {
    run("syntax", true, |c| match parse("config", text(c, "source").into()) {
        Err(e) if text(c, "ast").is_empty() => same("error", text(c, "error"), &lines(&[e])),
        Err(e) => Err(format!("unexpected error {e}")),
        Ok(_) if text(c, "ast").is_empty() => Err(format!("no error; want {}", text(c, "error"))),
        Ok(d) => same("tree", text(c, "ast"), &tree(&d)),
    });
}

fn tree(d: &Document) -> String {
    let at = |s: Span| {
        let (l, c) = d.at(s.start);
        format!("@{l}:{c}")
    };
    fn docs(d: &Document, doc: Option<Span>, pad: usize, out: &mut String) {
        if let Some(s) = doc {
            let (l, c) = d.at(s.start);
            let _ = writeln!(out, "{:pad$}docs:\n{:pad$}  Doc @{l}:{c}", "", "");
            for line in d.doc_text(s).split('\n') {
                let _ = writeln!(out, "{:pad$}    | {line}", "");
            }
        }
    }
    fn value(d: &Document, v: &Value, pad: usize, out: &mut String) {
        let (l, c) = d.at(v.span.start);
        let name = match &v.kind {
            Kind::Bool(b) => format!("BoolValue {b}"),
            Kind::Int(i) => format!("IntValue {i}"),
            Kind::Float(f) => format!("FloatValue {f}"),
            Kind::Str(s) => format!("StringValue {}", tandoor_xdl::syntax::quote(s)),
            Kind::Sym(s) => format!("SymbolValue :{s}"),
            Kind::Ident(s) => format!("IdentifierValue \"{s}\""),
            Kind::List(_) => "List".into(),
            Kind::Map(_) => "Map".into(),
            Kind::Block(b) if b.head.is_empty() => "Record".into(),
            Kind::Block(b) => format!("TypedRecord {}", b.head.iter().map(|h| format!("\"{}\"", h.text)).collect::<Vec<_>>().join(" ")),
        };
        let _ = writeln!(out, "{:pad$}{name} @{l}:{c}", "");
        docs(d, v.doc, pad + 2, out);
        let pad = pad + 2;
        match &v.kind {
            Kind::List(l) => l.iter().for_each(|v| value(d, v, pad, out)),
            Kind::Map(m) => {
                for e in m {
                    let (l, c) = d.at(e.key.span.start);
                    let _ = writeln!(out, "{:pad$}Entry @{l}:{c}", "");
                    docs(d, e.doc, pad + 2, out);
                    let _ = writeln!(out, "{:pad$}  key:", "");
                    value(d, &e.key, pad + 4, out);
                    let _ = writeln!(out, "{:pad$}  value:", "");
                    value(d, &e.value, pad + 4, out);
                }
            }
            Kind::Block(b) => props(d, b, pad, out),
            _ => {}
        }
    }
    fn props(d: &Document, b: &tandoor_xdl::syntax::Block, pad: usize, out: &mut String) {
        for p in &b.props {
            let (l, c) = d.at(p.name.span.start);
            let _ = writeln!(out, "{:pad$}Property \"{}\" @{l}:{c}", "", p.name.text);
            docs(d, p.doc, pad + 2, out);
            value(d, &p.value, pad + 2, out);
        }
    }
    let mut out = "ConfigFile @1:1\n".to_string();
    for b in &d.blocks {
        let heads: Vec<_> = b.head.iter().map(|h| format!("\"{}\"", h.text)).collect();
        let _ = writeln!(out, "  Body {} {}", heads.join(" "), at(b.span));
        docs(d, b.doc, 4, &mut out);
        props(d, b, 4, &mut out);
    }
    out
}

#[test]
fn evaluation() {
    run("eval", true, |c| {
        let schema = Schema::parse("schema.xdls", text(c, "schema")).map_err(|e| format!("schema: {e}"))?;
        let project = match c["rules"].as_str() {
            Some(r) => Some(parse(text(c, "rulesFile"), r.into()).map_err(|e| format!("rules: {e}"))?),
            None => None,
        };
        let mut wrong = vec![];
        let rules = match &project {
            Some(p) => Rules::read(&schema, p, false, &mut wrong),
            None => Rules::none(&schema),
        };
        same("errors in defaults", text(c, "rulesErrors"), &lines(&wrong)).or_else(|e| {
            // The reference calls some of them warnings.
            if text(c, "rulesErrors").is_empty() && wrong.iter().all(|w| w.message.contains("shadowed") || w.message.contains("cycle")) { Ok(()) } else { Err(e) }
        })?;
        if text(c, "config").is_empty() || !text(c, "rulesErrors").is_empty() {
            return Ok(());
        }
        let doc = match parse("config", text(c, "config").into()) {
            Ok(d) => d,
            Err(e) => return same("error", text(c, "errors"), &lines(&[e])),
        };
        let mut errors = vec![];
        let Some((root, preset)) = check(&schema, &rules, &doc, false, &mut errors) else {
            return same("errors", text(c, "errors"), &lines(&errors));
        };
        let mut merge = Merge::new(&schema, &rules, &doc);
        let rec = merge.root(root, preset, &doc.blocks[0]);
        errors.append(&mut merge.errors);
        // Tandoor leaves out two operations, and so does its list of them.
        let want = text(c, "errors").replace(", restrict}", "}").replace("sort, ", "").replace(" / 'restrict'", "");
        same("errors", &want, &lines(&errors))?;
        if errors.is_empty() && !text(c, "definition").is_empty() {
            let mut out = String::new();
            dump(&schema, &rules, text(c, "rulesFile"), &rec, "", 0, &mut out);
            same("values", &comparable(text(c, "definition")), &comparable(&out))?;
        }
        Ok(())
    });
}

/// Without what Tandoor does not keep: the elements that a `remove` took, and the rules shown as values (they are not
/// values in effect).
fn comparable(dump: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let mut inside = None;
    for l in dump.lines() {
        let pad = l.len() - l.trim_start().len();
        if inside.is_some_and(|p| pad > p) {
            continue;
        }
        inside = (l.contains(": [default] (") || l.contains(": [String: default] (")).then_some(pad);
        if !["removed: ", "unmatched remove: ", "(empty)"].iter().any(|p| l.trim_start().starts_with(p)) {
            out.push(l);
        }
    }
    out.join("\n")
}

fn dump(s: &Schema, rules: &Rules, file: &str, r: &Rec, how: &str, pad: usize, out: &mut String) {
    let scope = &s.scopes[r.scope];
    if pad == 0 || !how.is_empty() {
        let _ = writeln!(out, "{:pad$}{} ({} {})", "", scope.block, scope.kind.name(), scope.name);
    }
    let pad = pad + 2;
    if r.props.is_empty() && r.exts.is_empty() && !how.is_empty() {
        let _ = writeln!(out, "{:pad$}(empty)", "");
    }
    let by = |b: By| match b {
        By::Schema => "default".to_string(),
        By::File => "config".into(),
        By::Default(i) => format!("settings default for {}", rules.head(s, i as usize)),
        By::Preset(i) => {
            let p = &rules.presets[i as usize];
            let t = &s.scopes[p.target.unwrap()];
            format!("settings preset '{}' for {} {}", p.name, t.kind.name(), t.block)
        }
    };
    let part = |b: By| match b {
        By::Preset(i) => format!("({file}, settings preset '{}')", rules.presets[i as usize].name),
        By::Default(_) => format!("({file}, settings)"),
        b => format!("({})", by(b)),
    };
    for (i, item) in &r.props {
        let d = &scope.props[*i];
        let line = format!("{:pad$}{}: {}", "", d.name, s.ty_name(&d.ty));
        value(s, rules, file, item, line, Some(&d.ty), &format!(" ({})", by(item.at.by)), pad, out, &part);
    }
    for e in &r.exts {
        dump(s, rules, file, e, "ext", pad, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn value(s: &Schema, rules: &Rules, file: &str, item: &Item, line: String, declared: Option<&Ty>, by: &str, pad: usize, out: &mut String, part: &dyn Fn(By) -> String) {
    let union = declared.is_some_and(|d| d != item.ty);
    let own = s.ty_name(item.ty);
    match &item.val {
        Val::One(v) => {
            let v = match &v.kind {
                Kind::Ident(t) => tandoor_xdl::syntax::quote(t),
                _ => literal(v),
            };
            let _ = match (declared, union) {
                (_, true) => writeln!(out, "{line} = {own} {v}{by}"),
                _ => writeln!(out, "{line} = {v}{by}"),
            };
        }
        Val::Rec(r) => {
            let _ = writeln!(out, "{line}{}{by}", if union { format!(" = {own}") } else { String::new() });
            dump(s, rules, file, r, "", pad, out);
        }
        Val::Rules => {
            let _ = writeln!(out, "{line}{by}");
        }
        Val::List { items, mixed } => {
            let Ty::List(e) = item.ty else { panic!() };
            let line = if union { format!("{line} = {own}") } else { line };
            let _ = writeln!(out, "{line}{}", if *mixed { " (composed)" } else { by });
            let p = pad + 2;
            for (i, x) in items.iter().enumerate() {
                let simple = matches!(x.val, Val::One(_)) && !matches!(**e, Ty::Alias(_));
                let by = if *mixed { format!(" {}", part(x.at.by)) } else { String::new() };
                match &x.val {
                    Val::One(v) if simple => {
                        let _ = if *mixed { writeln!(out, "{:p$}[{i}]: {}{by}", "", literal(v)) } else { writeln!(out, "{:p$}{}", "", literal(v)) };
                    }
                    _ => value(s, rules, file, x, format!("{:p$}[{i}]: {}", "", s.ty_name(x.ty)), None, &by, p, out, part),
                }
            }
            if items.is_empty() {
                let _ = writeln!(out, "{:p$}(empty)", "");
            }
        }
        Val::Map { entries, mixed } => {
            let Ty::Map(_, e) = item.ty else { panic!() };
            let line = if union { format!("{line} = {own}") } else { line };
            let _ = writeln!(out, "{line}{}", if *mixed { " (composed)" } else { by });
            let p = pad + 2;
            for (k, x) in entries {
                let key = match &k.kind {
                    Kind::Ident(t) => tandoor_xdl::syntax::quote(t),
                    _ => literal(k),
                };
                let simple = matches!(x.val, Val::One(_)) && !matches!(**e, Ty::Alias(_));
                let by = if *mixed { format!(" {}", part(x.at.by)) } else { String::new() };
                match &x.val {
                    Val::One(v) if simple => {
                        let _ = writeln!(out, "{:p$}{key}: {}{by}", "", literal(v));
                    }
                    _ => value(s, rules, file, x, format!("{:p$}{key}: {}", "", s.ty_name(x.ty)), None, &by, p, out, part),
                }
            }
            if entries.is_empty() {
                let _ = writeln!(out, "{:p$}(empty)", "");
            }
        }
    }
}

#[test]
fn formatting() {
    run("format", true, |c| {
        let once = tandoor_xdl::format::format("config", text(c, "input")).map_err(|e| e.to_string())?;
        let twice = tandoor_xdl::format::format("config", &once).map_err(|e| format!("its own output: {e}\n{once}"))?;
        same("the same again", &once, &twice)?;
        same("text", text(c, "output"), &once)
    });
}

/// Laying out never changes what a file says, and doing it twice changes nothing.
#[test]
fn formatting_keeps_the_tree() {
    run("syntax", false, |c| {
        let Ok(before) = parse("config", text(c, "source").into()) else { return Ok(()) };
        let once = tandoor_xdl::format::format("config", text(c, "source")).map_err(|e| e.to_string())?;
        let after = parse("config", once.clone()).map_err(|e| format!("{e}\n{once}"))?;
        let bare = |d: &Document| tree(d).lines().map(|l| l.rfind(" @").map_or(l, |i| &l[..i]).to_string()).collect::<Vec<_>>().join("\n");
        same("tree", &bare(&before), &bare(&after))?;
        same("the same again", &once, &tandoor_xdl::format::format("config", &once).unwrap())
    });
}
