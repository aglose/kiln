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
