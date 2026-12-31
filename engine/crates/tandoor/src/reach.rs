//! Which steps a change can reach. A step that is left out must give the same output as before, so every doubt counts as "reached".
use std::collections::{HashMap, HashSet};

/// The same hash as `Names.hash` in the worker.
pub fn hash(scope: &str, name: &str) -> u64 {
    let step = |h: u64, c: u16| (h ^ c as u64).wrapping_mul(0x100000001b3);
    let h = scope.encode_utf16().fold(0xcbf29ce484222325, step);
    let h = name.encode_utf16().fold(step(h, 0xffff), step);
    h ^ h >> 32
}
/// The hash under which a source file looks up a class, given its name in class files (`a/b/C$D`).
pub fn class(c: &str) -> u64 {
    match c.rfind('$').filter(|&i| i > c.rfind('/').map_or(0, |s| s + 1)) {
        Some(i) => hash(&c[..i].replace(['/', '$'], "."), &c[i + 1..]),
        None => match c.rfind('/') { Some(i) => hash(&c[..i].replace('/', "."), &c[i + 1..]), None => hash("", c) },
    }
}

/// Every name a module looked up. `None` inside: for some file it is not known.
pub struct Names {
    all: Option<HashSet<u64>>,
    /// The names that every source looked up. Whatever a compiler plugin reads without a location is among them.
    pub every: HashSet<u64>,
    pub index: Option<crate::lookups::Index>,
}
impl Names {
    pub fn read(b: &[u8]) -> Result<Names, String> {
        let bad = || "the file with the names a module uses is damaged".to_string();
        let mut all = HashSet::new(); let mut every: Option<HashSet<u64>> = None; let mut i = 0;
        while i < b.len() {
            let l = u16::from_be_bytes(b.get(i..i + 2).ok_or_else(bad)?.try_into().unwrap()) as usize; i += 2 + l;
            let n = i32::from_be_bytes(b.get(i..i + 4).ok_or_else(bad)?.try_into().unwrap()); i += 4;
            if n < 0 { return Ok(Names::unknown()); }
            let e = i + 8 * n as usize; let row = b.get(i..e).ok_or_else(bad)?.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())); i = e;
            all.extend(row.clone());
            // The compiler reports nothing at all for some sources without code.
            if n > 0 { every = Some(match every { None => row.collect(), Some(mut names) => { let row: HashSet<u64> = row.collect(); names.retain(|h| row.contains(h)); names } }); }
        }
        Ok(Names { all: Some(all), every: every.unwrap_or_default(), index: None })
    }
    pub fn unknown() -> Names { Names { all: None, every: HashSet::new(), index: None } }
    pub fn known(&self) -> bool { self.all.is_some() }
    pub fn has(&self, h: u64) -> bool { self.all.as_ref().is_none_or(|s| s.contains(&h)) }
    /// One actual match, excluding the fallback when lookup history is missing.
    pub fn matching(&self, changed: &HashSet<u64>) -> Option<u64> {
        self.all.as_ref()?.intersection(changed).copied().min()
    }
    /// True if one of the changed names was looked up here.
    pub fn any(&self, changed: &HashSet<u64>) -> bool {
        match &self.all { None => !changed.is_empty(), Some(s) => { let (a, b) = if s.len() < changed.len() { (s, changed) } else { (changed, s) }; a.iter().any(|h| b.contains(h)) } }
    }
}

/// How the project's classes refer to each other in their declarations; what a code generator can walk along.
#[derive(Default)]
pub struct Classes<'a> { refs: HashMap<&'a str, &'a [String]>, /// Names made from another name: `Repo` leads to `Repo_Factory` and `Repo$Companion`, which generators look for by name.
    made: HashMap<&'a str, Vec<&'a str>> }
impl<'a> Classes<'a> {
    pub fn new(all: impl Iterator<Item = (&'a str, &'a [String])>) -> Self {
        let mut c = Classes::default();
        for (n, r) in all { c.refs.insert(n, r); for (i, _) in n.match_indices(['_', '$']) { if i > 0 { c.made.entry(&n[..i]).or_default().push(n); } } }
        c
    }
    /// Whether a changed class can be reached from `start`. Names of classes that do not exist count too: one of them may just have disappeared.
    pub fn reach(&self, start: impl Iterator<Item = &'a str>, changed: &HashSet<String>) -> bool {
        if changed.is_empty() { return false; }
        let mut seen = HashSet::new(); let mut todo: Vec<&str> = start.collect();
        while let Some(c) = todo.pop() {
            if !seen.insert(c) { continue; }
            if changed.contains(c) { return true; }
            // A new class made from this name is not among the old ones; its own name says where it belongs.
            if let Some(r) = self.refs.get(c) { todo.extend(r.iter().map(String::as_str)); }
            if let Some(m) = self.made.get(c) { todo.extend(m); }
        }
        // `X_Factory` has gone, so nothing leads to it any more, but `X` was reached.
        changed.iter().any(|c| c.match_indices(['_', '$']).any(|(i, _)| i > 0 && seen.contains(&c[..i])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn hashes_like_the_worker() {   // values printed by Names.hash
        include!("../tests/hashes.in").iter().for_each(|&(s, n, h)| assert_eq!(hash(s, n), h, "{s} {n}"));
        assert_eq!(class("a/b/C$D"), hash("a.b.C", "D")); assert_eq!(class("a/b/C"), hash("a.b", "C")); assert_eq!(class("C"), hash("", "C"));
    }
    #[test] fn unknown_names_count() {
        let mut f = vec![0, 1, b'a']; f.extend(1i32.to_be_bytes()); f.extend(7u64.to_be_bytes()); let n = Names::read(&f).unwrap(); let s = |v: &[u64]| v.iter().copied().collect::<HashSet<_>>();
        assert!(n.any(&s(&[7, 8])) && !n.any(&s(&[8])) && !n.any(&s(&[])));
        f.extend([0, 1, b'b']); f.extend((-1i32).to_be_bytes()); let n = Names::read(&f).unwrap(); assert!(n.any(&s(&[8])) && !n.any(&s(&[])));
        assert!(Names::read(&f[..f.len() - 1]).is_err());
    }
    #[test] fn walks_declarations_and_made_names() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>(); let (a, b, n) = (v(&["p/B"]), v(&["p/Gone"]), v(&[]));
        let all = [("p/A", &a[..]), ("p/B", &b[..]), ("p/B_Factory", &n[..]), ("p/Z", &n[..])]; let c = Classes::new(all.into_iter());
        let r = |x: &str| c.reach(["p/A"].into_iter(), &[x.to_string()].into());
        assert!(r("p/B") && r("p/B_Factory") && r("p/Gone") && r("p/A_New") && r("p/Gone$X")); assert!(!r("p/Z") && !r("p/Bx"));
    }
}
