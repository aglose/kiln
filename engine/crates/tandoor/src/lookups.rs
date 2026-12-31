//! Names.java writes a Java modified-UTF path, then a signed count and sorted hashes.
//! Keep unknown rows distinct from a known empty set. Never schedule work from this index.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
};

pub fn enabled() -> bool {
    crate::verify::enabled() || std::env::var("TANDOOR_LOOKUP_SHADOW").as_deref() == Ok("1")
}

pub type Rows = BTreeMap<String, Option<Vec<u64>>>;

pub fn rows(bytes: &[u8], out: &Path) -> Result<Rows, String> {
    parse_rows(bytes, Some(out))
}

pub fn raw_rows(bytes: &[u8]) -> Result<Rows, String> {
    parse_rows(bytes, None)
}

fn parse_rows(mut bytes: &[u8], out: Option<&Path>) -> Result<Rows, String> {
    let mut rows = Rows::new();
    const BAD: &str = "invalid Kotlin lookup records";
    while !bytes.is_empty() {
        let (len, rest) = bytes.split_at_checked(2).ok_or(BAD)?;
        let (path, rest) = rest
            .split_at_checked(u16::from_be_bytes(len.try_into().unwrap()) as usize)
            .ok_or(BAD)?;
        let path = simd_cesu8::mutf8::decode_strict(path).map_err(|_| BAD)?;
        if path.is_empty() || path.contains('\0') {
            return Err(BAD.into());
        }
        let key = match out.and_then(|base| Path::new(path.as_ref()).strip_prefix(base).ok()) {
            Some(p) => format!("@out/{}", p.display()),
            None => path.into_owned(),
        };
        let (n, rest) = rest.split_at_checked(4).ok_or(BAD)?;
        let n = i32::from_be_bytes(n.try_into().unwrap());
        let values = match n {
            -1 => {
                bytes = rest;
                None
            }
            0.. => {
                let (data, tail) = rest
                    .split_at_checked((n as usize).checked_mul(8).ok_or(BAD)?)
                    .ok_or(BAD)?;
                bytes = tail;
                Some(
                    data.chunks_exact(8)
                        .map(|v| u64::from_be_bytes(v.try_into().unwrap()))
                        .collect(),
                )
            }
            _ => return Err(BAD.into()),
        };
        if rows.insert(key, values).is_some() {
            return Err(BAD.into());
        }
    }
    if rows.is_empty() {
        return Err(BAD.into());
    }
    Ok(rows)
}

#[derive(Default)]
pub struct Index {
    files: Vec<String>,
    readers: HashMap<u64, Vec<usize>>,
    unknown: Vec<usize>,
}

impl Index {
    pub fn new(rows: Rows, root: &Path) -> Self {
        let mut index = Self::default();
        for (path, hashes) in rows {
            let id = index.files.len();
            let p = Path::new(&path);
            let label = if path.starts_with("@out/") {
                path
            } else if let Ok(relative) = p.strip_prefix(root) {
                relative.display().to_string()
            } else {
                format!("@external/{id}")
            };
            index.files.push(label);
            match hashes {
                None => index.unknown.push(id),
                Some(values) => {
                    for hash in values {
                        index.readers.entry(hash).or_default().push(id);
                    }
                }
            }
        }
        index
    }

    pub fn prediction(&self, changed: &HashSet<u64>) -> serde_json::Value {
        let matched: BTreeSet<_> = changed
            .iter()
            .filter_map(|h| self.readers.get(h))
            .flatten()
            .map(|&i| &self.files[i])
            .collect();
        let unknown: BTreeSet<_> = self.unknown.iter().map(|&i| &self.files[i]).collect();
        serde_json::json!({"directReaders":matched,"unknown":unknown,"sources":self.files.len()})
    }
}

/// Measure the last compiler invocation only. A rejected Metro trial is not
/// part of the replacement build, so flag the retry and withhold its counts.
/// IC rounds can overlap. Count each path once, without exporting any paths.
pub fn fanout(
    answer: &crate::worker::Msg,
    files: &BTreeMap<String, String>,
    modified: &[String],
    extra: usize,
    mode: &str,
    out: &Path,
) -> serde_json::Value {
    let kotlin = |path: &&String| path.ends_with(".kt");
    // A standalone edit gets its own input list. Literal compiles
    // have no IC round report. Calls must also have the worker's trace.
    let isolated = mode == "incremental" && answer.get("isolated-source").is_some_and(|file|
        modified.first().is_some_and(|s| s == file) && answer.list("compiled").any(|p| p == file));
    let mut requested: HashSet<_> = modified.iter().filter(kotlin).map(String::as_str).collect();
    // With the plugin table isolated, delegated interfaces may have
    // stayed out of the actual request. Count only confirmed roots.
    let mut extra = extra;
    if isolated {
        requested = answer.list("isolated-root").collect();
        extra = requested.len().saturating_sub(1);
    } else if mode == "incremental" && answer.get("isolated-root").is_some() {
        let before = requested.len();
        requested.retain(|p| answer.list("isolated-root").any(|root| root == *p));
        extra = extra.saturating_sub(before - requested.len());
    }
    // An isolated alias sends an unchanged witness straight to the compiler.
    // Count it once and only on the accepted incremental result.
    let witness = mode == "incremental" && answer.get("alias-witness").is_some_and(|path| {
        path.ends_with(".kt") && files.contains_key(path)
            && answer.list("compiled").any(|f| f == path) && requested.insert(path)
    });
    let mut report = serde_json::json!({
        "mode": if isolated { "isolated" } else { mode },
        "sources": files.keys().filter(kotlin).count(),
        "requested": requested.len(),
        "added": extra + usize::from(witness),
    });
    if mode == "retry" { return report; }
    let rounds = answer.list("round-size").map(str::parse::<usize>).collect::<Result<Vec<_>, _>>();
    let Ok(rounds) = rounds else { return report };
    let compiled: HashSet<_> = answer.list("compiled").collect();
    if compiled.iter().any(|&p| !files.contains_key(p) || !p.ends_with(".kt"))
        || isolated && compiled != requested { return report; }
    if !rounds.is_empty() {
        if answer.get("rounds").and_then(|n| n.parse().ok()) != Some(rounds.len())
            || rounds.iter().any(|&n| n > compiled.len())
            || rounds.iter().sum::<usize>() < compiled.len() { return report; }
        report["rounds"] = rounds.into();
    } else if !isolated || compiled.len() != 1 || answer.get("rounds").is_some() {
        return report;
    }
    report["compiled"] = compiled.len().into();
    report["generated"] = compiled.iter().filter(|p| Path::new(p).starts_with(out)).count().into();
    if mode == "incremental" {
        report["additional"] = compiled.difference(&requested).count().into();
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(path: &str, values: Option<&[u64]>) -> Vec<u8> {
        let p = simd_cesu8::mutf8::encode(path);
        let mut b = (p.len() as u16).to_be_bytes().to_vec();
        b.extend_from_slice(&p);
        b.extend(values.map_or(-1, |a| a.len() as i32).to_be_bytes());
        for v in values.unwrap_or_default() {
            b.extend(v.to_be_bytes());
        }
        b
    }
    #[test]
    fn fanout_counts_repeated_sources_once_and_rejects_unreliable_measurements() {
        use crate::worker::Msg;
        let files = ["a.kt", "b.kt", "out/ksp/c.kt", "other.java"]
            .map(|p| (p.to_string(), String::new())).into();
        let report = |a: &crate::worker::Msg, mode: &str| fanout(a, &files, &["a.kt".into(), "b.kt".into()], 1, mode, Path::new("out"));
        let answer = Msg::default().with("rounds", "2").all("round-size", ["2", "2"])
            .all("compiled", ["a.kt", "b.kt", "out/ksp/c.kt"]);
        assert_eq!(report(&answer, "incremental"), serde_json::json!({
            "mode": "incremental", "sources": 3, "requested": 2, "added": 1,
            "compiled": 3, "additional": 1, "generated": 1, "rounds": [2, 2]
        }));
        assert!(report(&answer, "retry").get("compiled").is_none());
        assert!(report(&Msg::default(), "incremental").get("compiled").is_none());
        let with = answer.clone().with("alias-witness", "out/ksp/c.kt");
        let accepted = report(&with, "incremental");
        assert_eq!(accepted["requested"], 3);
        assert_eq!(accepted["added"], 2);
        assert_eq!(accepted["additional"], 0);
        assert_eq!(report(&with, "retry"), report(&answer, "retry"));
        for path in ["b.kt", "unknown.kt"] {
            let uncounted = answer.clone().with("alias-witness", path);
            assert_eq!(report(&uncounted, "incremental"), report(&answer, "incremental"));
        }
        let literal = Msg::default().with("isolated-source", "a.kt")
            .with("isolated-root", "a.kt").with("compiled", "a.kt");
        assert_eq!(report(&literal, "incremental"), serde_json::json!({
            "mode":"isolated", "sources":3, "requested":1, "added":0,
            "compiled":1, "generated":0, "additional":0
        }));
        let call = literal.with("isolated-root", "b.kt").with("compiled", "b.kt");
        assert!(report(&call, "incremental").get("compiled").is_none());
        let call = call.with("rounds", "1").with("round-size", "2");
        assert_eq!(report(&call, "incremental")["rounds"], serde_json::json!([2]));
        let invalid = answer.with("compiled", "/private/foreign.kt");
        assert!(report(&invalid, "incremental").get("compiled").is_none());
    }

    #[test]
    fn direct_readers_are_unique_and_unknown_is_separate() {
        let bytes = [
            row("/p/🍞.kt", Some(&[1, 2])),
            row("/p/B.kt", Some(&[2])),
            row("/p/C.kt", Some(&[])),
            row("/private/D.kt", None),
        ]
        .concat();
        let index = Index::new(rows(&bytes, Path::new("/out")).unwrap(), Path::new("/p"));
        assert_eq!(
            index.prediction(&HashSet::from([1, 2])),
            serde_json::json!({"directReaders":["B.kt","🍞.kt"],"unknown":["@external/3"],"sources":4})
        );
        assert_eq!(
            index.prediction(&HashSet::from([3]))["directReaders"],
            serde_json::json!([])
        );
    }
    #[test]
    fn malformed_or_duplicate_rows_are_rejected() {
        let one = row("/o/File.kt", Some(&[9]));
        for i in 0..one.len() {
            assert!(rows(&one[..i], Path::new("/o")).is_err());
        }
        assert!(rows(&one.repeat(2), Path::new("/o")).is_err());
        assert_eq!(
            rows(&one, Path::new("/o")).unwrap(),
            rows(
                &row("/different/File.kt", Some(&[9])),
                Path::new("/different")
            )
            .unwrap()
        );
    }
}
