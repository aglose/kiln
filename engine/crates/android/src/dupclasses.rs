//! Finds classes that two inputs of the app bring. D8 would fail on them too, but late and with a poorer message.

use crate::error::{Error, Result};
use crate::zip::Archive;
use std::collections::HashMap;
use std::path::Path;

/// The classes of a jar, sorted, without `module-info` and what lies in META-INF. The core can keep it per jar.
pub fn class_list(jar: &Path) -> Result<Vec<String>> {
    let mut out: Vec<String> = Archive::open(jar)?.entries.into_iter().filter(|e| is_class(&e.name)).map(|e| e.name).collect();
    out.iter_mut().for_each(|n| n.truncate(n.len() - 6));
    out.sort_unstable();
    Ok(out)
}

fn is_class(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".class") && !lower.ends_with("module-info.class") && !lower.starts_with("meta-inf/") && !lower.starts_with("/meta-inf/")
}

/// `inputs` are (name for the message, classes). The error lists every class with all inputs that have it.
pub fn check(inputs: &[(&str, &[String])]) -> Result<()> {
    let mut owner: HashMap<&str, u32> = HashMap::with_capacity(inputs.iter().map(|i| i.1.len()).sum());
    let mut twice: Vec<&str> = Vec::new();
    for (i, (_, classes)) in inputs.iter().enumerate() {
        for c in *classes {
            if *owner.entry(c).or_insert(i as u32) != i as u32 {
                twice.push(c);
            }
        }
    }
    if twice.is_empty() {
        return Ok(());
    }
    twice.sort_unstable();
    twice.dedup();
    let lines: Vec<String> = twice
        .iter()
        .map(|c| {
            let mut who: Vec<&str> = inputs.iter().filter(|i| i.1.iter().any(|x| x == c)).map(|i| i.0).collect();
            who.sort_unstable();
            format!("the class {} is in {}", c.replace('/', "."), who.join(" and "))
        })
        .collect();
    Err(Error::new(format!("{}\nTwo libraries bring the same class. Exclude one of them, or use versions that do not overlap.", lines.join("\n"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_all_owners() {
        let l = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (a, b, c) = (l(&["a/A", "a/B"]), l(&["a/C"]), l(&["a/B", "a/C"]));
        assert!(check(&[("x.jar", &a), ("y.jar", &b)]).is_ok());
        let e = check(&[("z.jar", &c), ("x.jar", &a), ("y.jar", &b)]).unwrap_err().0;
        assert!(e.starts_with("the class a.B is in x.jar and z.jar\nthe class a.C is in y.jar and z.jar\n"), "{e}");
        assert!(is_class("a/B.class") && !is_class("META-INF/versions/9/a/B.class") && !is_class("module-info.class"));
    }
}
