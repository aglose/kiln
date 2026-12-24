//! Versions, compared as Gradle compares them.
use std::cmp::Ordering;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Part<'a> { Number(&'a str), Word(&'a str) }
/// Split at `.`, `-`, `_`, `+` and wherever digits and letters meet.
fn parts(v: &str) -> impl Iterator<Item = Part<'_>> {
    let digit = |c: char| c.is_ascii_digit(); let mut rest = Some(v).filter(|v| !v.is_empty());
    std::iter::from_fn(move || {
        let r = rest?; let first = r.chars().next(); let stop = |c: char| matches!(c, '.' | '-' | '_' | '+');
        let end = r.find(|c| stop(c) || first.is_some_and(|f| digit(f) != digit(c))).unwrap_or(r.len()); let p = &r[..end];
        rest = match r[end..].chars().next() { None => None, Some(c) if stop(c) => Some(&r[end + 1..]).filter(|r| !r.is_empty()), Some(_) => Some(&r[end..]) };
        // A number that does not fit is a word for Gradle.
        Some(if p.parse::<i64>().is_ok() && first.is_some_and(digit) { Part::Number(p) } else { Part::Word(p) })
    })
}
fn special(w: &str) -> i32 { match w.to_ascii_lowercase().as_str() { "dev" => -1, "rc" => 1, "snapshot" => 2, "final" => 3, "ga" => 4, "release" => 5, "sp" => 6, _ => 0 } }
pub fn compare(a: &str, b: &str) -> Ordering {
    if a == b { return Ordering::Equal; } let (mut x, mut y) = (parts(a), parts(b));
    loop {
        let o = match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            // `1.0.1` is above `1.0`, and `1.0-rc` is below it.
            (Some(Part::Number(_)), None) => Ordering::Greater, (None, Some(Part::Number(_))) => Ordering::Less, (Some(_), None) => Ordering::Less, (None, Some(_)) => Ordering::Greater,
            (Some(Part::Number(p)), Some(Part::Number(q))) => { let (p, q) = (p.trim_start_matches('0'), q.trim_start_matches('0')); p.len().cmp(&q.len()).then_with(|| p.cmp(q)) }
            (Some(Part::Number(_)), Some(_)) => Ordering::Greater, (Some(_), Some(Part::Number(_))) => Ordering::Less,
            (Some(Part::Word(p)), Some(Part::Word(q))) if p == q => Ordering::Equal,
            (Some(Part::Word(p)), Some(Part::Word(q))) => { let (i, j) = (special(p), special(q)); if i != 0 || j != 0 { return i.cmp(&j); } p.cmp(q) }
        };
        if o != Ordering::Equal { return o; }
    }
}

/// The part before the first qualifier, and whether that is all of it.
fn base(v: &str) -> (&str, bool) {
    let b = v.as_bytes(); let end = (0..b.len()).find(|&i| matches!(b[i], b'-' | b'_' | b'+') || (i > 0 && b[i - 1] != b'.' && b[i] != b'.' && b[i].is_ascii_digit() != b[i - 1].is_ascii_digit())).unwrap_or(b.len()); (v.get(..end).unwrap_or(v), end == b.len())
}
/// Which of several versions a graph gets: the highest base first, and only then the highest version. `1.0.1` wins over `1.0-5`, though alone `1.0-5` is higher.
pub fn best<'a>(all: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    let top = all.clone().map(|v| base(v).0).max_by(|a, b| compare(a, b))?; all.filter(|v| base(v).0 == top).max_by(|a, b| compare(a, b))
}

/// What is asked for. Only the first two occur in what libraries publish.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask { Nothing, Exact(String), Prefix(String), Range { low: Option<(String, bool)>, high: Option<(String, bool)> }, Latest }
impl Ask {
    pub fn parse(v: &str) -> Ask {
        let v = v.trim(); if v.is_empty() { return Ask::Nothing; } if v == "+" || v.starts_with("latest.") { return Ask::Latest; } if let Some(p) = v.strip_suffix('+') { return Ask::Prefix(p.into()); }
        let (f, l) = (v.chars().next().unwrap(), v.chars().last().unwrap()); if !"[](".contains(f) || !"[])".contains(l) || v.len() < 3 { return Ask::Exact(v.into()); }
        let inner = &v[1..v.len() - 1]; let Some((a, b)) = inner.split_once(',') else { return Ask::Exact(inner.trim().into()) }; let (a, b) = (a.trim(), b.trim());
        if a == b && !a.is_empty() && f == '[' && l == ']' { return Ask::Exact(a.into()); }
        Ask::Range { low: (!a.is_empty()).then(|| (a.into(), f == '[')), high: (!b.is_empty()).then(|| (b.into(), l == ']')) }
    }
    pub fn dynamic(&self) -> bool { !matches!(self, Ask::Nothing | Ask::Exact(_)) }
    pub fn accepts(&self, v: &str) -> bool {
        match self {
            Ask::Nothing | Ask::Latest => true, Ask::Exact(x) => x == v, Ask::Prefix(p) => v.starts_with(p.as_str()),
            Ask::Range { low, high } => low.as_ref().is_none_or(|(l, with)| match compare(v, l) { Ordering::Greater => true, Ordering::Equal => *with, Ordering::Less => false })
                && high.as_ref().is_none_or(|(h, with)| match compare(v, h) { Ordering::Less => *with || !v.starts_with(h.as_str()), Ordering::Equal => *with, Ordering::Greater => false }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn as_gradle_orders_them() {
        let l = ["1.0-dev", "1.0-alpha01", "1.0-alpha02", "1.0-alpha10", "1.0-beta01", "1.0-rc1", "1.0-rc2", "1.0-SNAPSHOT", "1.0-final", "1.0-ga", "1.0-release", "1.0-sp1", "1.0", "1.0.1", "1.1", "1.10", "2.0.0-dev", "2.0.0", "33.3.1-android", "33.3.1-jre", "33.4.0-android"];
        for (i, a) in l.iter().enumerate() { for (j, b) in l.iter().enumerate() { assert_eq!(compare(a, b), i.cmp(&j), "{a} {b}"); } }
        let l = ["2.0.0-dev", "2.0.0-dev-123", "2.0.0-Beta1", "2.0.0-alpha", "2.0.0-beta1", "2.0.0-RC", "2.0.0-RC1", "2.0.0-SNAPSHOT", "2.0.0"]; for w in l.windows(2) { assert_eq!(compare(w[0], w[1]), Ordering::Less, "{w:?}"); }
        let l = ["1.0-final", "1.0", "1.0.0-alpha01", "1.0.0", "1.0.1", "1.0-5"]; for w in l.windows(2) { assert_eq!(compare(w[0], w[1]), Ordering::Less, "{w:?}"); }
        assert_eq!(compare("4.1.110.Final", "4.1.110"), Ordering::Less); assert_eq!(compare("1.0", "9999.0-empty-to-avoid-conflict-with-guava"), Ordering::Less);
        assert_eq!(best(["1.0-5", "1.0.1"].into_iter()), Some("1.0.1")); assert_eq!(best(["33.3.1-jre", "33.4.0-android", "33.3.1-android"].into_iter()), Some("33.4.0-android"));
        assert_eq!(Ask::parse("[22.1.2]"), Ask::Exact("22.1.2".into())); let r = Ask::parse("[1.0,2.0)"); assert!(r.accepts("1.0") && r.accepts("1.9.9") && !r.accepts("2.0") && !r.accepts("2.0-alpha01")); assert!(Ask::parse("1.+").accepts("1.7") && !Ask::parse("1.+").accepts("2.0"));
        assert_eq!(compare("1.0", "1-0"), Ordering::Equal); assert_eq!(compare("1.01", "1.1"), Ordering::Equal);
    }
}
