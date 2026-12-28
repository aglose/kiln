//! Reads the configuration language (`.xdl`) into a tree of byte ranges over the unchanged text.
//!
//! Nothing is thrown away: comments and layout stay in the text, and every node knows its range, so an edit is a
//! replacement of a few bytes and leaves the rest as it was. The grammar and the texts of the errors are those of the
//! reference parser of XDL (github.com/gradle/xdl, `libs/data`), plus a hint that says how to fix it. One rule is
//! stricter: a value starts on the line of its name, as XDL's own editor grammar wants it.

use crate::diag::Diag;

pub type Pos = u32;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub struct Span {
    pub start: Pos,
    pub end: Pos,
}

impl Span {
    pub fn text(self, source: &str) -> &str {
        &source[self.start as usize..self.end as usize]
    }
}

/// A file: the text, where its lines start, and its top-level blocks.
#[derive(Debug, Clone)]
pub struct Document {
    /// Relative to the project's root, with `/`.
    pub file: String,
    pub text: String,
    pub blocks: Vec<Block>,
    lines: Vec<Pos>,
}

#[derive(Debug, Clone)]
pub struct Block {
    /// From the head, or from `{` when there is none, to after `}`.
    pub span: Span,
    /// The names of the head: none for `{ ... }`, several for `A & B { ... }`. A name can be qualified (`a.B`).
    pub head: Vec<Name>,
    /// Where `{` is.
    pub open: Pos,
    pub props: Vec<Prop>,
    pub doc: Option<Span>,
}

#[derive(Debug, Clone)]
pub struct Name {
    pub text: Box<str>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Prop {
    pub name: Name,
    pub value: Value,
    pub doc: Option<Span>,
}

#[derive(Debug, Clone)]
pub struct Value {
    pub kind: Kind,
    pub span: Span,
    /// The `///` lines above a list element.
    pub doc: Option<Span>,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Bool(bool),
    Int(i64),
    /// As written, since `1.10` and `1.1` are not the same text.
    Float(Box<str>),
    Str(Box<str>),
    /// Without its colon.
    Sym(Box<str>),
    /// A map key without quotes; reads as a string.
    Ident(Box<str>),
    List(Vec<Value>),
    Map(Vec<Entry>),
    Block(Block),
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub key: Value,
    pub value: Value,
    pub doc: Option<Span>,
}

impl Block {
    pub fn get(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| &*p.name.text == name)
    }

    pub fn head_text(&self) -> String {
        self.head.iter().map(|n| &*n.text).collect::<Vec<_>>().join(" & ")
    }
}

impl Value {
    /// What a person would call it, as in "expected String, got Int".
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Bool(_) => "Bool",
            Kind::Int(_) => "Int",
            Kind::Float(_) => "Float",
            Kind::Str(_) | Kind::Ident(_) => "String",
            Kind::Sym(_) => "Symbol",
            Kind::List(_) => "list",
            Kind::Map(_) => "map",
            Kind::Block(_) => "record",
        }
    }

    /// The same value, whatever its layout, quotes and comments.
    pub fn same(&self, other: &Value) -> bool {
        match (&self.kind, &other.kind) {
            (Kind::Bool(a), Kind::Bool(b)) => a == b,
            (Kind::Int(a), Kind::Int(b)) => a == b,
            (Kind::Float(a), Kind::Float(b)) => a.parse::<f64>().ok() == b.parse::<f64>().ok(),
            (Kind::Str(a) | Kind::Ident(a), Kind::Str(b) | Kind::Ident(b)) => a == b,
            (Kind::Sym(a), Kind::Sym(b)) => a == b,
            (Kind::List(a), Kind::List(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same(b)),
            (Kind::Map(a), Kind::Map(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.key.same(&b.key) && a.value.same(&b.value))
            }
            (Kind::Block(a), Kind::Block(b)) => {
                a.head_text() == b.head_text()
                    && a.props.len() == b.props.len()
                    && a.props.iter().all(|p| b.get(&p.name.text).is_some_and(|q| p.value.same(&q.value)))
            }
            _ => false,
        }
    }
}

impl Document {
    /// The text and its lines, before anything is read from it.
    pub(crate) fn unread(file: &str, text: String) -> Document {
        let mut lines = vec![0];
        lines.extend(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i as Pos + 1));
        Document { file: file.into(), text, blocks: vec![], lines }
    }

    /// Line and column of a byte, both from 1; the column counts characters.
    pub fn at(&self, pos: Pos) -> (u32, u32) {
        let line = self.lines.partition_point(|&l| l <= pos) - 1;
        let start = self.lines[line] as usize;
        let end = (pos as usize).min(self.text.len());
        (line as u32 + 1, self.text[start..end].chars().count() as u32 + 1)
    }

    pub fn error(&self, pos: Pos, message: impl Into<String>, hint: impl Into<String>) -> Diag {
        let (line, column) = self.at(pos);
        Diag { file: self.file.clone(), line, column, message: message.into(), hint: hint.into() }
    }

    /// The text of a `///` run without its slashes.
    pub fn doc_text(&self, doc: Span) -> String {
        doc_lines(doc.text(&self.text)).collect::<Vec<_>>().join("\n")
    }
}

/// The lines of a `///` run, without the slashes and one space after them.
pub(crate) fn doc_lines(run: &str) -> impl Iterator<Item = &str> {
    run.split('\n').map(|l| {
        let l = l.trim_start().trim_start_matches("///").trim_end_matches('\r');
        l.strip_prefix(' ').unwrap_or(l)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum T {
    Ident,
    True,
    False,
    Int,
    Float,
    Str,
    Sym,
    Doc,
    Newline,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Dot,
    Amp,
    Equals,
    Bad,
    Eof,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Token {
    pub t: T,
    pub start: Pos,
    pub end: Pos,
}

pub fn is_name(text: &str) -> bool {
    let b = text.as_bytes();
    !b.is_empty() && name_start(b[0]) && b.iter().all(|&c| name_part(c)) && text != "true" && text != "false"
}

pub(crate) fn name_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn name_part(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// One token at `i`, or none for spaces and `//` comments; and where to go on.
pub(crate) fn lex(s: &[u8], mut i: usize) -> (Option<Token>, usize) {
    let start = i;
    let token = |t, end: usize| (Some(Token { t, start: start as Pos, end: end as Pos }), end);
    let run = |mut i: usize, f: fn(u8) -> bool| {
        while i < s.len() && f(s[i]) {
            i += 1
        }
        i
    };
    let Some(&c) = s.get(i) else { return token(T::Eof, i) };
    match c {
        b' ' | b'\t' | b'\r' => (None, i + 1),
        b'\n' => token(T::Newline, run(i, |c| matches!(c, b'\n' | b' ' | b'\t' | b'\r'))),
        b'/' if s.get(i + 1) == Some(&b'/') => {
            if s.get(i + 2) != Some(&b'/') {
                return (None, run(i, |c| c != b'\n'));
            }
            // A run of `///` lines is one token, without the newline that ends it.
            loop {
                i = run(i, |c| c != b'\n');
                let next = run(i + 1, |c| c == b' ' || c == b'\t');
                if !s.get(next..).is_some_and(|r| r.starts_with(b"///")) {
                    // The newline belongs to the run, so that no separator follows it.
                    return (Some(Token { t: T::Doc, start: start as Pos, end: i as Pos }), (i + 1).min(s.len()));
                }
                i = next;
            }
        }
        b'{' => token(T::LBrace, i + 1),
        b'}' => token(T::RBrace, i + 1),
        b'[' => token(T::LBracket, i + 1),
        b']' => token(T::RBracket, i + 1),
        b',' => token(T::Comma, i + 1),
        b'.' => token(T::Dot, i + 1),
        b'&' => token(T::Amp, i + 1),
        b'=' => token(T::Equals, i + 1),
        b':' if s.get(i + 1).is_some_and(|&c| name_start(c)) => token(T::Sym, run(i + 1, |c| name_part(c) || c == b'.')),
        b':' => token(T::Colon, i + 1),
        b'"' => {
            i += 1;
            while i < s.len() && s[i] != b'"' && s[i] != b'\n' {
                i += if s[i] == b'\\' { 2 } else { 1 };
            }
            if s.get(i) == Some(&b'"') { token(T::Str, i + 1) } else { token(T::Bad, i.min(s.len())) }
        }
        b'r' if s.get(i + 1) == Some(&b'"') => {
            i = run(i + 2, |c| c != b'"');
            if i < s.len() { token(T::Str, i + 1) } else { token(T::Bad, i) }
        }
        c if name_start(c) => {
            i = run(i, name_part);
            token(match &s[start..i] { b"true" => T::True, b"false" => T::False, _ => T::Ident }, i)
        }
        c if c.is_ascii_digit() => {
            i = run(i, |c| c.is_ascii_digit());
            if s.get(i) == Some(&b'.') && s.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                return token(T::Float, run(i + 1, |c| c.is_ascii_digit()));
            }
            token(T::Int, i)
        }
        // A whole character, also when it takes several bytes.
        _ => token(T::Bad, run(i + 1, |c| c & 0xC0 == 0x80)),
    }
}

/// The value of a string as written, raw or with escapes.
pub(crate) fn unquote(written: &str) -> Box<str> {
    if let Some(raw) = written.strip_prefix("r\"") {
        return raw[..raw.len() - 1].into();
    }
    let inner = &written[1..written.len() - 1];
    if !inner.contains('\\') {
        return inner.into();
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next().unwrap_or('\\') {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            },
            c => c,
        });
    }
    out.into()
}

/// A string as Tandoor writes it.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Reads a file. The error is the first one: what follows a syntax error cannot be judged.
pub fn parse(file: &str, text: String) -> Result<Document, Diag> {
    let mut doc = Document::unread(file, text);
    let text = std::mem::take(&mut doc.text);
    let result = Parser::new(&text).file();
    doc.text = text;
    match result {
        Ok(blocks) => {
            doc.blocks = blocks;
            Ok(doc)
        }
        Err(f) => Err(doc.error(f.at, f.message, f.hint)),
    }
}

/// Reads one value on its own, such as the text an edit gives.
pub fn parse_value(text: &str) -> Result<Value, String> {
    let mut p = Parser::new(text);
    let read = |p: &mut Parser| {
        p.newlines();
        let v = p.value()?;
        p.newlines();
        if p.t.t != T::Eof {
            return fail(p.t.start, "more than one value", "");
        }
        Ok(v)
    };
    read(&mut p).map_err(|f: Fail| format!("'{}' is not one value: {}", text.trim(), f.message))
}

pub(crate) struct Fail {
    pub at: Pos,
    pub message: String,
    pub hint: String,
}

pub(crate) fn fail<R>(at: Pos, message: impl Into<String>, hint: impl Into<String>) -> Result<R, Fail> {
    Err(Fail { at, message: message.into(), hint: hint.into() })
}

/// Nesting is limited so that a broken or hostile file cannot use up the stack.
const MAX_DEPTH: u32 = 256;

pub(crate) struct Parser<'a> {
    s: &'a str,
    /// The token to look at next.
    pub t: Token,
    next: usize,
    /// Where the token before it ended.
    before: Pos,
    depth: u32,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        let mut p = Parser { s, t: Token { t: T::Eof, start: 0, end: 0 }, next: 0, before: 0, depth: 0 };
        p.advance();
        p.before = 0;
        p
    }

    fn scan(&self, mut i: usize) -> (Token, usize) {
        loop {
            let (t, next) = lex(self.s.as_bytes(), i);
            i = next;
            if let Some(t) = t {
                return (t, i);
            }
        }
    }

    pub(crate) fn advance(&mut self) -> Token {
        let old = self.t;
        self.before = old.end;
        (self.t, self.next) = self.scan(self.next);
        old
    }

    pub(crate) fn text(&self, t: Token) -> &'a str {
        &self.s[t.start as usize..t.end as usize]
    }

    pub(crate) fn shown(&self) -> &'a str {
        if self.t.t == T::Eof { "end of input" } else { self.text(self.t) }
    }

    pub(crate) fn newlines(&mut self) {
        while self.t.t == T::Newline {
            self.advance();
        }
    }

    pub(crate) fn separators(&mut self) -> bool {
        let mut seen = false;
        while matches!(self.t.t, T::Newline | T::Comma) {
            self.advance();
            seen = true;
        }
        seen
    }

    pub(crate) fn doc(&mut self) -> Option<Span> {
        (self.t.t == T::Doc).then(|| self.advance()).map(|t| Span { start: t.start, end: t.end })
    }

    fn file(&mut self) -> Result<Vec<Block>, Fail> {
        let mut blocks = vec![];
        self.newlines();
        while self.t.t != T::Eof {
            let doc = self.doc();
            self.newlines();
            let opens = matches!(self.scan(self.next).0.t, T::LBrace | T::Amp | T::Dot);
            if self.t.t != T::Ident || (!blocks.is_empty() && !opens) {
                let wanted = if blocks.is_empty() { "a body block or end of input" } else { "end of input" };
                let hint = if self.t.t == T::RBrace { "there is one '}' too many" } else { "" };
                return fail(self.t.start, format!("unexpected '{}'; expected {wanted}", self.shown()), hint);
            }
            let start = self.t.start;
            let head = self.head("expected a body block or end of input")?;
            // Where the reference reports it: after the newlines, or at the end of the head when nothing follows.
            self.newlines();
            if self.t.t != T::LBrace {
                let at = if self.t.t == T::Eof { self.before } else { self.t.start };
                return fail(at, "expected '{' after body name", "a file is `kind { ... }`, for example `androidLibrary { ... }`");
            }
            let mut b = self.block(head, start)?;
            b.doc = doc;
            blocks.push(b);
            self.newlines();
        }
        Ok(blocks)
    }

    pub(crate) fn name(&mut self, message: &str) -> Result<Token, Fail> {
        match self.t.t {
            T::Ident => Ok(self.advance()),
            T::True | T::False => fail(self.t.start, format!("'{}' is a reserved keyword", self.shown()), "put quotes around it"),
            _ => fail(self.t.start, message, ""),
        }
    }

    fn head(&mut self, message: &str) -> Result<Vec<Name>, Fail> {
        let mut head = vec![self.dotted(message)?];
        while self.t.t == T::Amp {
            self.advance();
            self.newlines();
            head.push(self.dotted("expected a scope name after '&'")?);
        }
        Ok(head)
    }

    fn dotted(&mut self, message: &str) -> Result<Name, Fail> {
        let first = self.name(message)?;
        let mut span = Span { start: first.start, end: first.end };
        if self.t.t != T::Dot {
            return Ok(Name { text: self.text(first).into(), span });
        }
        let mut text = self.text(first).to_string();
        while self.t.t == T::Dot {
            self.advance();
            let part = self.name("expected identifier after '.'")?;
            text.push('.');
            text.push_str(self.text(part));
            span.end = part.end;
        }
        Ok(Name { text: text.into(), span })
    }

    /// From `{` to `}`.
    fn block(&mut self, head: Vec<Name>, start: Pos) -> Result<Block, Fail> {
        let open = self.deeper()?.start;
        let mut props = vec![];
        self.separators();
        while !matches!(self.t.t, T::RBrace | T::Eof) {
            let doc = self.doc();
            if doc.is_some() {
                self.separators();
            }
            props.push(self.prop(doc)?);
            self.separators();
        }
        if self.t.t != T::RBrace {
            return fail(self.t.start, "unexpected end of input; expected '}'", self.opened(open, '}'));
        }
        self.depth -= 1;
        let end = self.advance().end;
        Ok(Block { span: Span { start, end }, head, open, props, doc: None })
    }

    fn deeper(&mut self) -> Result<Token, Fail> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return fail(self.t.start, "nesting too deep", "");
        }
        Ok(self.advance())
    }

    fn opened(&self, at: Pos, close: char) -> String {
        let line = self.s[..at as usize].matches('\n').count() + 1;
        format!("add '{close}': the '{}' on line {line} is not closed", &self.s[at as usize..at as usize + 1])
    }

    fn prop(&mut self, doc: Option<Span>) -> Result<Prop, Fail> {
        let message = format!("expected a property name, got '{}'", self.shown());
        let name = self.name(&message)?;
        let text = self.text(name);
        match self.t.t {
            T::Equals => {
                return fail(self.t.start, "unexpected '='; properties are separated from their values by whitespace", format!("write `{text} value`"))
            }
            T::Colon => {
                return fail(self.t.start, "unexpected ':'; ':' is only valid inside '[...]' map literals", format!("write `{text} value`"))
            }
            // The end of a block is the reference's place for this error; a value on a later line is Tandoor's own rule.
            T::Newline | T::RBrace | T::Eof => {
                let newline = self.t.t == T::Newline;
                self.newlines();
                let at = if newline && !matches!(self.t.t, T::RBrace | T::Eof) { name.end } else { self.t.start };
                let hint = format!("a value stands on the line of its name; to switch something on, write `{text} {{}}`");
                return fail(at, format!("expected a value after property name '{text}'"), hint);
            }
            _ => {}
        }
        let value = self.value()?;
        Ok(Prop { name: Name { text: text.into(), span: Span { start: name.start, end: name.end } }, value, doc })
    }

    pub(crate) fn value(&mut self) -> Result<Value, Fail> {
        let t = self.t;
        let text = self.text(t);
        let kind = match t.t {
            T::True => Kind::Bool(true),
            T::False => Kind::Bool(false),
            T::Int => match text.parse() {
                Ok(i) => Kind::Int(i),
                Err(_) => return fail(t.start, "integer literal out of range", ""),
            },
            T::Float => Kind::Float(text.into()),
            T::Str => Kind::Str(unquote(text)),
            T::Sym => Kind::Sym(text[1..].into()),
            T::LBracket => return self.list_or_map(),
            T::LBrace => {
                let b = self.block(vec![], t.start)?;
                return Ok(Value { span: b.span, kind: Kind::Block(b), doc: None });
            }
            T::Ident => return self.typed(),
            T::Colon => return fail(t.start, "expected symbol name after ':'", "a symbol is written `:name`"),
            T::Doc => {
                let m = "unexpected doc comment; doc comments must precede a top-level body, property, map entry, or list element";
                return fail(t.start, m, "use `//` here, or move it above the name");
            }
            T::Bad if text.starts_with('"') => return fail(t.start, "unterminated string literal", "add the closing '\"'"),
            T::Bad if text.starts_with("r\"") => return fail(t.start, "unterminated raw string literal", "add the closing '\"'"),
            T::Bad => {
                let hint = if text == "'" { "text is written in double quotes" } else { "" };
                return fail(t.start, format!("unexpected character '{text}'"), hint);
            }
            _ => return fail(t.start, format!("expected a value, got '{}'", self.shown()), ""),
        };
        self.advance();
        Ok(Value { kind, span: Span { start: t.start, end: t.end }, doc: None })
    }

    /// `Name { ... }` where a value stands.
    fn typed(&mut self) -> Result<Value, Fail> {
        let t = self.t;
        if !matches!(self.scan(self.next).0.t, T::LBrace | T::Amp | T::Dot) {
            let name = self.text(t);
            let m = format!("unexpected identifier '{name}'; bare identifiers are only valid as map keys");
            return fail(t.start, m, format!("write \"{name}\" for text, or :{name} for a name"));
        }
        let head = self.head("expected a scope name")?;
        if self.t.t != T::LBrace {
            let text = head.iter().map(|n| &*n.text).collect::<Vec<_>>().join(" & ");
            if head.len() == 1 && text.contains('.') {
                let m = format!("unexpected qualified name '{text}'; quote it for a string value (\"{text}\") or open a block after it ('{text} {{...}}')");
                let hint = if text.starts_with("libs.") || text.starts_with("projects.") { format!("write :{text}") } else { String::new() };
                return fail(t.start, m, hint);
            }
            let at = if self.t.t == T::Eof { self.before } else { self.t.start };
            return fail(at, format!("expected '{{' after '{text}'"), "");
        }
        let b = self.block(head, t.start)?;
        Ok(Value { span: b.span, kind: Kind::Block(b), doc: None })
    }

    /// The first thing after `[` can be a value or a key; the token after it decides.
    fn key(&mut self) -> Result<Value, Fail> {
        let t = self.t;
        if t.t == T::Ident && !matches!(self.scan(self.next).0.t, T::LBrace | T::Amp | T::Dot) {
            self.advance();
            return Ok(Value { kind: Kind::Ident(self.text(t).into()), span: Span { start: t.start, end: t.end }, doc: None });
        }
        self.value()
    }

    fn list_or_map(&mut self) -> Result<Value, Fail> {
        let open = self.deeper()?.start;
        self.separators();
        let kind = if self.t.t == T::Colon {
            self.advance();
            self.separators();
            if self.t.t != T::RBracket {
                let end = if self.t.t == T::Eof { "unexpected end of input; " } else { "" };
                return fail(self.t.start, format!("{end}expected ']' after ':'; '[:]' is the empty-map literal"), "");
            }
            Kind::Map(vec![])
        } else if self.t.t == T::RBracket {
            Kind::List(vec![])
        } else {
            let doc = self.doc();
            if doc.is_some() {
                self.separators();
            }
            let mut first = self.key()?;
            if self.t.t == T::Colon {
                self.advance();
                self.separators();
                let mut entries = vec![Entry { key: first, value: self.value()?, doc }];
                while self.another(open)? {
                    let doc = self.doc();
                    if doc.is_some() {
                        self.separators();
                    }
                    let key = self.key()?;
                    if self.t.t != T::Colon {
                        let m = format!("expected ':' after map key '{}'", key_shown(&key));
                        return fail(self.t.start, m, "every entry of a map is `key: value`");
                    }
                    self.advance();
                    self.separators();
                    entries.push(Entry { key, value: self.value()?, doc });
                }
                Kind::Map(entries)
            } else {
                if let Kind::Ident(name) = &first.kind {
                    let m = format!("unexpected identifier '{name}'; bare identifiers are only valid as map keys");
                    return fail(first.span.start, m, format!("write \"{name}\" for text, or :{name} for a name"));
                }
                first.doc = doc;
                let mut items = vec![first];
                while self.another(open)? {
                    let doc = self.doc();
                    if doc.is_some() {
                        self.separators();
                    }
                    let mut v = self.value()?;
                    v.doc = doc;
                    items.push(v);
                }
                Kind::List(items)
            }
        };
        self.depth -= 1;
        let end = self.advance().end;
        Ok(Value { kind, span: Span { start: open, end }, doc: None })
    }

    /// After an item: is there another one, or `]`?
    fn another(&mut self, open: Pos) -> Result<bool, Fail> {
        let separated = self.separators();
        match self.t.t {
            T::RBracket => Ok(false),
            T::Eof => fail(self.t.start, "unexpected end of input; expected ']'", self.opened(open, ']')),
            T::RBrace => fail(self.t.start, "expected ']'", self.opened(open, ']')),
            _ if !separated => fail(self.t.start, "expected ']'", "put a comma or a new line between two items"),
            _ => Ok(true),
        }
    }
}

/// A key as an error names it.
fn key_shown(key: &Value) -> String {
    match &key.kind {
        Kind::Bool(b) => b.to_string(),
        Kind::Int(i) => i.to_string(),
        Kind::Float(f) => f.to_string(),
        Kind::Str(s) | Kind::Ident(s) => s.to_string(),
        Kind::Sym(s) => format!(":{s}"),
        Kind::List(_) | Kind::Map(_) => "[...]".into(),
        Kind::Block(b) if b.head.is_empty() => "{...}".into(),
        Kind::Block(b) => format!("{} {{...}}", b.head_text()),
    }
}
