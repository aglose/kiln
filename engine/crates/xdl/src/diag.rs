//! An error or a warning with its place, what is wrong, and the likely fix.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diag {
    /// Relative to the project's root.
    pub file: String,
    /// From 1.
    pub line: u32,
    /// From 1, in characters.
    pub column: u32,
    pub message: String,
    /// How to fix it; empty when that is not known.
    pub hint: String,
}

impl fmt::Display for Diag {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}:{}: {}", self.file, self.line, self.column, self.message)?;
        if !self.hint.is_empty() {
            write!(f, "\n  fix: {}", self.hint)?;
        }
        Ok(())
    }
}

/// The candidates nearest to a mistyped name, at most three, in the order given.
pub fn did_you_mean<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let wanted = name.to_lowercase();
    let mut near: Vec<(usize, &str)> = vec![];
    let mut starts: Vec<&str> = vec![];
    for c in candidates {
        let other = c.to_lowercase();
        let d = distance(&wanted, &other);
        if near.iter().any(|(_, n)| *n == c) {
            continue;
        }
        // Tandoor's names are long words put together, so a third of the letters may differ.
        if d <= (name.chars().count().max(c.chars().count()) / 3).max(1) {
            near.push((d, c));
        }
        let shorter = wanted.len().min(other.len());
        if shorter >= 3 && (wanted.starts_with(&other) || other.starts_with(&wanted)) && !starts.contains(&c) {
            starts.push(c);
        }
    }
    let Some(best) = near.iter().map(|n| n.0).min() else {
        starts.truncate(3);
        return starts;
    };
    near.into_iter().filter(|n| n.0 <= best + 1).take(3).map(|n| n.1).collect()
}

/// `; did you mean 'x'?`, or nothing.
pub fn mean(name: &str, candidates: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let all: Vec<String> = candidates.into_iter().map(|c| c.as_ref().to_string()).collect();
    match did_you_mean(name, all.iter().map(String::as_str)).as_slice() {
        [] => String::new(),
        [one] => format!("; did you mean '{one}'?"),
        many => format!("; did you mean one of {}?", many.iter().map(|m| format!("'{m}'")).collect::<Vec<_>>().join(", ")),
    }
}

/// Letters to add, remove or change, where two swapped neighbours count as one.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut rows = [vec![0; b.len() + 1], (0..=b.len()).collect(), vec![0; b.len() + 1]];
    for i in 0..a.len() {
        rows[2][0] = i + 1;
        for j in 0..b.len() {
            let same = usize::from(a[i] != b[j]);
            let mut d = (rows[1][j] + same).min(rows[1][j + 1] + 1).min(rows[2][j] + 1);
            if i > 0 && j > 0 && a[i] == b[j - 1] && a[i - 1] == b[j] {
                d = d.min(rows[0][j - 1] + 1);
            }
            rows[2][j + 1] = d;
        }
        rows.rotate_left(1);
    }
    rows[1][b.len()]
}
