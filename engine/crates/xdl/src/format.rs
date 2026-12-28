//! The one way to lay out a file: XDL's canonical form (`docs/specs/canonical-format.md` of the reference).
//!
//! Two spaces, 100 columns. A block keeps the form it has: on one line, or one property per line. A list or a map is
//! on one line when it fits and has no comma at its end. Tandoor decides two points for itself: properties on one line
//! are separated by commas, since XDL's editor grammar wants them, and a comment at the end of a line stays there, so
//! that it does not end up at the next item.

use crate::diag::Diag;
use crate::syntax::{doc_lines, lex, parse, Block, Document, Entry, Kind, Pos, Prop, Span, Value};
use std::fmt::Write;

pub const WIDTH: usize = 100;

/// The canonical form of a file. `format(format(x))` is `format(x)`.
pub fn format(file: &str, text: &str) -> Result<String, Diag> {
    print(file, text, false)
}

/// The canonical form in which a block on one line that has become too long also gets one property per line. An edit
/// and the converter use it, since nobody chose the form of what they write.
pub(crate) fn lay_out(file: &str, text: &str) -> Result<String, Diag> {
    print(file, text, true)
}

fn print(file: &str, text: &str, fold: bool) -> Result<String, Diag> {
    let doc = parse(file, text.into())?;
    let mut p = Printer { fold, comments: comments(&doc.text), d: &doc, next: 0, last: 0, out: String::with_capacity(text.len() + 64) };
    for (i, b) in doc.blocks.iter().enumerate() {
        if i > 0 {
            p.out.push('\n');
        }
        p.comments_to(start(b.doc, b.span), 0, false);
        p.docs(b.doc, 0);
        p.head(b);
        p.block(b, 0, 0);
        p.end_of_line(b.span.end);
        p.out.push('\n');
        p.last = b.span.end;
    }
    if p.next < p.comments.len() {
        if !doc.blocks.is_empty() {
            p.out.push('\n');
        }
        p.last = doc.text.len() as Pos;
        p.comments_to(Pos::MAX, 0, false);
    }
    Ok(p.out)
}

/// The `//` comments, which the tree does not have.
fn comments(text: &str) -> Vec<Span> {
    let s = text.as_bytes();
    let (mut out, mut i) = (vec![], 0);
    while i < s.len() {
        let (token, next) = lex(s, i);
        if token.is_none() && s[i] == b'/' {
            let end = i + text[i..next].trim_end().len();
            out.push(Span { start: i as Pos, end: end as Pos });
        }
        i = next;
    }
    out
}

fn start(doc: Option<Span>, span: Span) -> Pos {
    doc.map_or(span.start, |d| d.start)
}

/// An item of a block, a list or a map.
enum Item<'d> {
    Prop(&'d Prop),
    Value(&'d Value),
    Entry(&'d Entry),
}

impl Item<'_> {
    fn start(&self) -> Pos {
        match self {
            Item::Prop(p) => start(p.doc, p.name.span),
            Item::Value(v) => start(v.doc, v.span),
            Item::Entry(e) => start(e.doc, e.key.span),
        }
    }

    fn doc(&self) -> Option<Span> {
        match self {
            Item::Prop(p) => p.doc,
            Item::Value(v) => v.doc,
            Item::Entry(e) => e.doc,
        }
    }

    fn end(&self) -> Pos {
        match self {
            Item::Prop(p) => p.value.span.end,
            Item::Value(v) => v.span.end,
            Item::Entry(e) => e.value.span.end,
        }
    }
}

struct Printer<'d> {
    d: &'d Document,
    /// Breaks blocks that do not fit on their line.
    fold: bool,
    comments: Vec<Span>,
    /// The next comment to print.
    next: usize,
    /// Where the source of what was printed last ends.
    last: Pos,
    out: String,
}

impl<'d> Printer<'d> {
    fn source(&self, from: Pos, to: Pos) -> &'d str {
        &self.d.text[from as usize..to as usize]
    }

    fn column(&self) -> usize {
        self.out[self.out.rfind('\n').map_or(0, |i| i + 1)..].chars().count()
    }

    /// The comments before `to`, each on its own line; in a block, one empty line stays where there was one.
    fn comments_to(&mut self, to: Pos, pad: usize, gaps: bool) {
        while let Some(&c) = self.comments.get(self.next).filter(|c| c.start < to) {
            self.gap(c.start, gaps);
            let _ = writeln!(self.out, "{:pad$}{}", "", c.text(&self.d.text));
            self.last = c.end;
            self.next += 1;
        }
        if to != Pos::MAX {
            self.gap(to, gaps);
        }
    }

    fn gap(&mut self, to: Pos, gaps: bool) {
        if gaps && self.last < to && self.source(self.last, to).bytes().filter(|b| *b == b'\n').count() > 1 && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    /// A comment that follows on the same line.
    fn end_of_line(&mut self, end: Pos) {
        if let Some(c) = self.comments.get(self.next).filter(|c| c.start >= end && !self.source(end, c.start).contains('\n')) {
            let _ = write!(self.out, " {}", c.text(&self.d.text));
            self.last = c.end;
            self.next += 1;
        } else {
            self.last = end;
        }
    }

    fn docs(&mut self, doc: Option<Span>, pad: usize) {
        for line in doc.iter().flat_map(|d| doc_lines(d.text(&self.d.text))) {
            let _ = writeln!(self.out, "{:pad$}{}", "", format!("/// {line}").trim_end());
        }
    }

    fn head(&mut self, b: &Block) {
        if !b.head.is_empty() {
            self.out.push_str(&b.head_text());
            self.out.push(' ');
        }
    }

    fn commented(&self, s: Span) -> bool {
        self.comments.iter().any(|c| c.start >= s.start && c.end <= s.end)
    }

    /// Whether the items between two brackets were written on one line, with no comma at the end and no comment.
    fn one_line(&self, open: Pos, close: Pos, items: &[Item], newlines: bool) -> bool {
        let mut from = open;
        for i in items {
            if i.doc().is_some() || newlines && self.source(from, i.start()).contains('\n') {
                return false;
            }
            from = i.end();
        }
        let tail = self.source(from, close);
        // What stands before the last bracket is only layout, a comma or a comment.
        if tail.contains(',') || tail.contains('/') || newlines && tail.contains('\n') {
            return false;
        }
        let mut from = open;
        for i in items {
            if self.source(from, i.start()).contains("//") {
                return false;
            }
            from = i.end();
        }
        true
    }

    /// A value on one line, or none when it must take several.
    fn flat(&self, v: &Value) -> Option<String> {
        let text = v.span.text(&self.d.text);
        match &v.kind {
            Kind::Int(i) => Some(i.to_string()),
            Kind::List(_) | Kind::Map(_) => {
                let items = items(v);
                if items.is_empty() {
                    return Some(if matches!(v.kind, Kind::List(_)) { "[]" } else { "[:]" }.into());
                }
                if !self.one_line(v.span.start + 1, v.span.end - 1, &items, false) {
                    return None;
                }
                let parts = items.iter().map(|i| self.flat_item(i)).collect::<Option<Vec<_>>>()?;
                Some(format!("[{}]", parts.join(", ")))
            }
            Kind::Block(b) => {
                let head = if b.head.is_empty() { String::new() } else { b.head_text() + " " };
                if b.props.is_empty() {
                    return (!self.commented(v.span)).then(|| head + "{}");
                }
                let items: Vec<_> = b.props.iter().map(Item::Prop).collect();
                if !self.one_line(b.open + 1, b.span.end - 1, &items, true) {
                    return None;
                }
                let parts = items.iter().map(|i| self.flat_item(i)).collect::<Option<Vec<_>>>()?;
                Some(format!("{head}{{ {} }}", parts.join(", ")))
            }
            _ if text.contains('\n') => None,
            _ => Some(text.into()),
        }
    }

    fn flat_item(&self, i: &Item) -> Option<String> {
        match i {
            Item::Prop(p) => Some(format!("{} {}", p.name.text, self.flat(&p.value)?)),
            Item::Value(v) => self.flat(v),
            Item::Entry(e) => Some(format!("{}: {}", self.flat(&e.key)?, self.flat(&e.value)?)),
        }
    }

    fn item(&mut self, i: &Item, pad: usize) {
        match i {
            Item::Prop(p) => {
                self.out.push_str(&p.name.text);
                self.out.push(' ');
                self.value(&p.value, pad, 0);
            }
            Item::Value(v) => self.value(v, pad, 1),
            Item::Entry(e) => {
                self.value(&e.key, pad, 0);
                self.out.push_str(": ");
                self.value(&e.value, pad, 1);
            }
        }
    }

    /// `after` is what follows on the same line, such as the comma in a list.
    fn value(&mut self, v: &Value, pad: usize, after: usize) {
        if let Kind::Block(b) = &v.kind {
            self.head(b);
            return self.block(b, pad, after);
        }
        if !matches!(v.kind, Kind::List(_) | Kind::Map(_)) {
            let text = self.flat(v).unwrap_or_else(|| v.span.text(&self.d.text).into());
            self.out.push_str(&text);
            return;
        }
        let items = items(v);
        if items.is_empty() && !self.commented(v.span) {
            self.out.push_str(if matches!(v.kind, Kind::List(_)) { "[]" } else { "[:]" });
            return;
        }
        match self.flat(v).filter(|_| !items.is_empty()) {
            Some(f) if self.column() + f.chars().count() + after <= WIDTH => self.out.push_str(&f),
            _ => {
                self.out.push('[');
                if items.is_empty() && matches!(v.kind, Kind::Map(_)) {
                    self.out.push(':');
                }
                self.lines(&items, v.span.start + 1, v.span.end - 1, pad, ",", false);
                self.out.push(']');
            }
        }
    }

    fn block(&mut self, b: &Block, pad: usize, after: usize) {
        if b.props.is_empty() && !self.commented(b.span) {
            self.out.push_str("{}");
            return;
        }
        let items: Vec<_> = b.props.iter().map(Item::Prop).collect();
        if !items.is_empty() && self.one_line(b.open + 1, b.span.end - 1, &items, true) && (!self.fold || self.fits(&items, after)) {
            self.out.push_str("{ ");
            for (n, i) in items.iter().enumerate() {
                if n > 0 {
                    self.out.push_str(", ");
                }
                self.item(i, pad);
            }
            self.out.push_str(" }");
            return;
        }
        self.out.push('{');
        self.lines(&items, b.open + 1, b.span.end - 1, pad, "", true);
        self.out.push('}');
    }

    /// Whether `{ ... }` with these items has room on this line.
    fn fits(&self, items: &[Item], after: usize) -> bool {
        let parts: Option<Vec<_>> = items.iter().map(|i| self.flat_item(i).map(|t| t.chars().count() + 2)).collect();
        parts.is_some_and(|p| self.column() + p.iter().sum::<usize>() + 2 + after <= WIDTH)
    }

    /// One item per line, up to the closing bracket.
    fn lines(&mut self, items: &[Item], open: Pos, close: Pos, pad: usize, comma: &str, gaps: bool) {
        let inner = pad + 2;
        self.end_of_line(open);
        self.out.push('\n');
        self.last = open;
        for i in items {
            self.comments_to(i.start(), inner, gaps);
            self.docs(i.doc(), inner);
            let _ = write!(self.out, "{:inner$}", "");
            self.item(i, inner);
            self.out.push_str(comma);
            self.end_of_line(i.end());
            self.out.push('\n');
        }
        while self.comments.get(self.next).is_some_and(|c| c.start < close) {
            let to = self.comments[self.next].end;
            self.comments_to(to, inner, gaps);
        }
        let _ = write!(self.out, "{:pad$}", "");
        self.last = close + 1;
    }
}

fn items(v: &Value) -> Vec<Item<'_>> {
    match &v.kind {
        Kind::List(l) => l.iter().map(Item::Value).collect(),
        Kind::Map(m) => m.iter().map(Item::Entry).collect(),
        _ => vec![],
    }
}
