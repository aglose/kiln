//! Kotlin attaches plugin reads without a location to every compiled source.
//! Partial compilation can omit those reads when the graph lives elsewhere.
use crate::{
    engine::{Engine, Rec, Res, Ver},
    files::remove,
    shape,
    worker::{Answer, Msg},
};
use std::{collections::{BTreeMap, HashSet}, fs, path::Path};

/// In Rec.files order. Keep the ordinary content hash for generated sources,
/// Java, and everything outside the small grammar in shape::metro_bodies.
/// Never replace the real source hashes used by the build or action cache.
pub fn inputs(dir: &Path, r: &Rec, old: Option<&Rec>) -> Option<Vec<String>> {
    let prior =
        old.filter(|o| o.files.keys().eq(r.files.keys()) && o.gives.len() == r.files.len() + 1);
    let mut keys = Vec::with_capacity(r.files.len() + 1);
    for (i, (file, digest)) in r.files.iter().enumerate() {
        if let Some(o) = prior.filter(|o| o.files.get(file) == Some(digest)) {
            keys.push(o.gives[i].clone());
            continue;
        }
        let path = Path::new(file);
        if file.ends_with(".kt")
            && path.starts_with(dir)
            && fs::metadata(path).ok()?.len() <= 256 << 10
        {
            let data = fs::read(path).ok()?;
            if &blake3::hash(&data).to_hex()[..32] != digest {
                return None;
            }
            if let Some(key) = shape::metro_bodies(&data) {
                keys.push(key);
                continue;
            }
        }
        keys.push(digest.clone());
    }
    Some(keys)
}

#[derive(Debug, PartialEq)]
pub struct Edit {
    // Package names are needed when an explicit import replaces a
    // same-package function, or vice versa.
    files: Vec<(String, String, Changes)>,
    /// For any other edit of ordinary functions, here or in a dependency.
    pub outside: Option<Outside>,
}

/// An edit that Metro cannot have looked at. Every source of the last whole
/// compile has the names that plugins read without a location. None of them may
/// change. Some unchanged sources are compiled along: what a plugin newly reads
/// would be recorded for them, too.
#[derive(Debug, PartialEq)]
pub struct Outside {
    every: HashSet<u64>,
    pub witnesses: Vec<String>,
}

// Kotlin 2.4.21 unconditionally adds the previous plugin sources to *every*
// round and deletes their generated outputs. For a single neutral edit to a
// plain file, keep this table and the corresponding outputs together. The
// caller has already verified the digest of the entire IC tree. Never parse
// or rewrite individual entries in Kotlin's persistent maps.
fn plain_body(request: &Msg, edit: &Edit) -> bool {
    if edit.outside.is_some() || !edit.files.is_empty()
        || request.get("libs-same") != Some("true") || request.get("removed").is_some()
    { return false; }
    let mut files = request.list("modified");
    let Some(file) = files.next() else { return false };
    files.next().is_none() && file.ends_with(".kt")
        && fs::read(file).is_ok_and(|s| !s.contains(&b'@'))
}

fn only_modified(request: &Msg, answer: &Msg) -> bool {
    answer.get("rounds") == Some("1") && answer.list("round-size").eq(["1"])
        && answer.list("compiled").eq(request.list("modified"))
}

/// Per source below `dir` its [`shape::frame`].
pub fn frames(dir: &Path, r: &Rec, old: Option<&Rec>) -> BTreeMap<String, String> {
    r.files.iter().filter(|(file, _)| file.ends_with(".kt") && Path::new(file).starts_with(dir)).filter_map(|(file, digest)| {
        if let Some(f) = old.filter(|o| o.files.get(file) == Some(digest)).and_then(|o| o.frames.get(file)) {
            return Some((file.clone(), f.clone()));
        }
        let text = fs::read_to_string(file).ok()?;
        if &blake3::hash(text.as_bytes()).to_hex()[..32] != digest { return None; }
        Some((file.clone(), shape::frame(&text)?))
    }).collect()
}

type Changes = std::collections::BTreeSet<(String, String)>;

fn substitutions(old: &str, new: &str) -> Option<(String, Changes)> {
    let mut before = old.split(',');
    let mut after = new.split(',');
    let key = before.next()?;
    if key != after.next()? {
        return None;
    }
    let (_, package) = key.split_once(':')?;
    let mut changes = Changes::new();
    loop {
        match (before.next(), after.next()) {
            (None, None) => break,
            (Some(x), Some(y)) if x == y => (),
            (Some(x), Some(y)) if !x.is_empty() && !y.is_empty() => {
                changes.insert((x.to_owned(), y.to_owned()));
            }
            _ => return None,
        }
    }
    (!changes.is_empty()).then(|| (package.to_owned(), changes))
}

pub fn eligible(old: &Rec, new: &Rec, keys: &[String]) -> Option<Edit> {
    let (_, prev) = old.gives.split_last()?;
    if old.key != new.key
        || old.files == new.files
        || !old.files.keys().eq(new.files.keys())
        || old.saw != new.saw
        || old.compiled != new.compiled
        || prev.len() != keys.len()
        || keys.len() != new.files.len()
    {
        return None;
    }
    let mut files = vec![];
    for ((file, digest), (a, b)) in old.files.iter().zip(prev.iter().zip(keys)) {
        if a == b {
            continue;
        }
        if new.files[file] == *digest {
            return None;
        }
        let (package, changes) = substitutions(a, b)?;
        files.push((file.clone(), package, changes));
    }
    Some(Edit { files, outside: None })
}

/// A compiler plugin's unlocated reads occur in every nonempty row.
/// Unknown rows disqualify the entire attempt, unlike proven empty files.
fn shared_reads(rows: &crate::lookups::Rows) -> Option<HashSet<u64>> {
    let mut every: Option<HashSet<u64>> = None;
    for row in rows.values() {
        let row = row.as_ref()?;
        if row.is_empty() { continue; }
        if let Some(names) = &mut every {
            // Names.java sorts the hashes as signed longs.
            names.retain(|h| row.binary_search_by_key(&(*h as i64), |x| *x as i64).is_ok());
        } else {
            every = Some(row.iter().copied().collect());
        }
    }
    every.filter(|set| !set.is_empty())
}

// A new unlocated read appears in every compiled row. It cannot hide among
// ordinary reads if the witnesses' old rows intersect only on shared names.
// Prefer files already required for delegation when they give that proof.
// Names.verifyOutside still checks the actual rows and independent omissions.
type Witness<'a> = (&'a str, &'a [u64]);

fn witnesses(every: &HashSet<u64>, required: &[Witness], extra: &[Witness]) -> Vec<String> {
    let independent = |row: &[u64], reads: &[u64]| row.iter().all(|h| {
        every.contains(h) || reads.binary_search_by_key(&(*h as i64), |x| *x as i64).is_err()
    });
    // Every candidate contains `every`. A row with nothing else, for example
    // an empty source with plugin reads, covers all new names on its own.
    for &(file, row) in required {
        if row.len() == every.len() { return vec![file.to_owned()]; }
    }
    if let [(a, left), (b, right)] = required {
        if independent(left, right) { return vec![a.to_string(), b.to_string()]; }
    }
    for &(file, row) in extra {
        if row.len() == every.len() { return vec![file.to_owned()]; }
        for &(other, reads) in required {
            if independent(row, reads) { return vec![other.to_owned(), file.to_owned()]; }
        }
    }
    extra.iter().map(|(file, _)| (*file).to_owned()).collect()
}

impl Engine {
    /// The same sources, with changes in ordinary functions only, and
    /// dependencies in which no name changed that a plugin may have read.
    pub fn outside_metro(&self, at: &Path, old: &Rec, new: &Rec, delegation: &crate::ksp::Delegation) -> Res<Option<Edit>> {
        let changed: Vec<&String> = new.files.iter().filter(|(f, h)| old.files.get(*f) != Some(*h)).map(|x| x.0).collect();
        if old.key != new.key || !old.files.keys().eq(new.files.keys())
            || !old.saw.iter().map(|(id, _)| id).eq(new.saw.iter().map(|(id, _)| id))
            || old.compiled.len() != new.compiled.len()
            || changed.iter().any(|f| !new.frames.contains_key(*f) || old.frames.get(*f) != new.frames.get(*f)) { return Ok(None); }
        let Ok(bytes) = fs::read(at.join("names")) else { return Ok(None) };
        let Ok(rows) = crate::lookups::raw_rows(&bytes) else { return Ok(None) };
        let Some(every) = shared_reads(&rows) else { return Ok(None) };
        let diff = self.changed_names(&old.saw, &new.saw, &self.kotlin_tools()?)?;
        let diff = diff.get().unwrap().as_ref().map_err(String::clone)?;
        if !every.is_disjoint(diff) { return Ok(None); }
        // The smallest ones that nothing in this edit concerns.
        let interfaces: HashSet<_> = delegation.sources(true).collect();
        let delegated: HashSet<_> = delegation.sources(false).collect();
        let mut calm: Vec<_> = rows.iter().filter_map(|(file, row)| {
            let row = row.as_ref().filter(|row| !row.is_empty())?;
            let required = interfaces.contains(file);
            // A delegated interface can double as a witness only if it is a
            // recognized local source. Never add a generated wrapper here.
            if delegated.contains(file) && !(required && new.frames.contains_key(file)) { return None; }
            (file.ends_with(".kt") && new.files.contains_key(file) && !changed.contains(&file)
                && !row.iter().any(|h| diff.contains(h))).then_some((row.len(), file, row.as_slice(), required))
        }).collect();
        calm.sort_unstable();
        // Metro generates nothing for a file without annotations. What it
        // generated for a witness would count as changed, see compile.rs.
        let plain = |required| calm.iter().filter_map(|&(_, file, row, already_needed)| {
            if already_needed != required { return None; }
            let text = fs::read(file).ok()?;
            (!text.contains(&b'@')).then_some((file.as_str(), row))
        }).take(2).collect::<Vec<_>>();
        let witnesses = witnesses(&every, &plain(true), &plain(false));
        if witnesses.is_empty() { return Ok(None); }
        Ok(Some(Edit { files: vec![], outside: Some(Outside { every, witnesses }) }))
    }

    /// The caller owns the busy marker. Nothing is indexed, cached or made
    /// available to downstream steps until this check or the retry succeeds.
    pub fn metro_compile(
        &self,
        at: &Path,
        mut request: Msg,
        edit: Edit,
        why: &mut String,
        version: &str,
        reuse_contributions: bool,
    ) -> Res<(Answer, Option<String>)> {
        let mut check_abi = false;
        let mut attempt = request.clone().with("verify-metro", "true");
        for file in edit.outside.iter().flat_map(|o| &o.witnesses) { attempt = attempt.with("witness", file); }
        for (file, package, changes) in &edit.files {
            for (from, to) in changes {
                check_abi |= from.starts_with('*') || from.contains(" as ") || to.contains(" as ");
                attempt = attempt
                    .with("rename-file", file)
                    .with("rename-package", package)
                    .with("rename-from", from)
                    .with("rename-to", to);
            }
        }
        let worker = self.worker()?;
        let plugins = at.join("ic/caches-jvm/compilerPluginFiles");
        let saved = at.join("ic/previous-compilerPluginFiles");
        let isolated = reuse_contributions
            && plugins.join("sources-referenced-by-plugins.tab").is_file()
            && plain_body(&request, &edit)
            && !saved.exists() && fs::rename(&plugins, &saved).is_ok();
        if isolated {
            // Require the compiler itself to confirm the one-file round,
            // even when the user has not requested diagnostics.
            if attempt.get("fanout").is_none() { attempt = attempt.with("fanout", "true"); }
            check_abi = true;
        }
        let result = worker.call(attempt);
        drop(worker);
        // Kotlin may itself fall back to rebuilding and clear the entire IC
        // directory. If the old table is lost, discard the trial and all its
        // caches below. The compiling marker stays set throughout.
        let restored = !isolated || (remove(&plugins).is_ok() && fs::rename(&saved, &plugins).is_ok());
        let verified = result.ok().filter(|a| {
            restored && !a.notes.iter().any(|n| n.error) && a.msg.get("metro-verified") == Some("true")
                && (!isolated || only_modified(&request, &a.msg))
        });
        if let (Some(answer), Some(outside)) = (&verified, &edit.outside) {
            // Whatever changed in the module's own declarations must be out of Metro's sight as well.
            let tools = Msg::default().all("compiler", request.list("compiler")).all("plugin", request.list("plugin"));
            if let Some(old) = self.ver(version) {
                let snap = self.snapshot(&at.join("kotlin"), &tools)?;
                let one = |snap: &str| [(version.to_string(), Ver { snap: snap.into(), ..Default::default() })];
                let diff = self.changed_names(&one(&old.snap), &one(&snap), &tools)?;
                if diff.get().unwrap().as_ref().map_err(String::clone)?.is_disjoint(&outside.every) {
                    self.publish_warnings(answer);
                    why.push_str(", incremental Kotlin for an edit outside Metro");
                    return Ok((verified.unwrap(), Some(snap)));
                }
            }
        } else if let Some(answer) = verified {
            // Imports and isolated edits must preserve the ABI. Reuse this
            // snapshot when indexing the result so it is taken just once.
            let checked = if check_abi {
                let tools = Msg::default()
                    .all("compiler", request.list("compiler"))
                    .all("plugin", request.list("plugin"));
                self.ver(version).and_then(|old| {
                    self.snapshot(&at.join("kotlin"), &tools)
                        .ok()
                        .filter(|snap| *snap == old.snap)
                })
            } else {
                None
            };
            if !check_abi || checked.is_some() {
                // Publish diagnostics only once the entire batch is accepted.
                self.publish_warnings(&answer);
                why.push_str(if isolated {
                    ", incremental Kotlin for Metro body edit, reused unchanged contributions"
                } else if edit.files.is_empty() {
                    ", incremental Kotlin for Metro body edit"
                } else {
                    ", incremental Kotlin for Metro reference change"
                });
                return Ok((answer, checked));
            }
        }
        why.push_str(", full compilation after Metro lookup check");
        for part in ["ic", "kotlin", "names"] {
            remove(&at.join(part))?;
        }
        request.0.retain(|(k, _)| {
            !matches!(k.as_str(), "changes" | "modified" | "removed" | "libs-same")
        });
        self.call(
            request
                .with("changes", "unknown")
                .with("libs-same", "false"),
        )
        .map(|answer| (answer, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Ver;

    #[test]
    fn isolated_body_requires_one_matching_file_in_one_confirmed_round() {
        let request = Msg::default().with("modified", "Body.kt");
        let round = Msg::default().with("rounds", "1").with("round-size", "1");
        assert!(!only_modified(&request, &Msg::default()));
        assert!(!only_modified(&request, &round));
        assert!(!only_modified(&request, &round.clone().with("compiled", "Other.kt")));
        let ok = round.with("compiled", "Body.kt");
        assert!(only_modified(&request, &ok));
        assert!(!only_modified(&request, &ok.clone().with("compiled", "Other.kt")));
        assert!(!only_modified(&request, &ok.with("round-size", "1")));
    }

    #[test]
    fn shared_lookups_require_complete_rows_and_java_order() {
        let mut rows = crate::lookups::Rows::from([
            ("a".into(), Some(vec![u64::MAX, 1, 2])),
            ("b".into(), Some(vec![u64::MAX, 2, 3])),
            ("empty".into(), Some(vec![])),
        ]);
        assert_eq!(shared_reads(&rows), Some(HashSet::from([u64::MAX, 2])));
        rows.insert("unknown".into(), None);
        assert_eq!(shared_reads(&rows), None);
        rows.insert("unknown".into(), Some(vec![1]));
        assert_eq!(shared_reads(&rows), None);
    }

    #[test]
    fn one_plain_row_with_only_shared_reads_covers_every_new_probe() {
        let every = HashSet::from([u64::MAX, 1]);
        let only: Witness = ("Only.kt", &[u64::MAX, 1]);
        let other: Witness = ("Other.kt", &[u64::MAX, 1, 2]);
        assert_eq!(witnesses(&every, &[], &[only, other]), ["Only.kt"]);
        assert_eq!(witnesses(&every, &[only], &[other]), ["Only.kt"]);
        assert_eq!(witnesses(&every, &[], &[other]), ["Other.kt"]);
        assert!(witnesses(&every, &[], &[]).is_empty());
    }

    #[test]
    fn delegated_interfaces_must_expose_all_nonshared_probes() {
        let every = HashSet::from([1]);
        let api: Witness = ("Api.kt", &[u64::MAX, 1, 2]);
        let parent: Witness = ("Parent.kt", &[1, 3]);
        let same: Witness = ("Same.kt", &[u64::MAX, 1]);
        let overlap: Witness = ("Overlap.kt", &[1, 2]);
        let other: Witness = ("Other.kt", &[1, 4]);
        // Kotlin compares hashes as signed longs. A shared negative hash
        // between two rows can hide a new plugin read from both.
        assert_eq!(witnesses(&every, &[api], &[same, overlap]), ["Same.kt", "Overlap.kt"]);
        assert_eq!(witnesses(&every, &[api], &[same, other]), ["Api.kt", "Other.kt"]);
        assert_eq!(witnesses(&every, &[api, parent], &[other]), ["Api.kt", "Parent.kt"]);
        assert_eq!(witnesses(&every, &[api, parent], &[("Only.kt", &[1])]), ["Api.kt", "Parent.kt"]);
        assert!(witnesses(&every, &[api, same], &[]).is_empty());
    }

    #[test]
    fn expression_before_a_modified_declaration() {
        let key = |value: &str, next: &str| {
            let source = format!("fun a(): String = \"{value}\"\n{next}");
            shape::metro_bodies(source.as_bytes()).unwrap_or(source)
        };
        for prefix in [
            "public", "private", "protected", "internal", "override", "suspend",
            "public override suspend", "@Composable", "@Inject", "@demo.A(1, nested(2))\nprivate",
            "// comment\n/* doc */ @Inject public",
        ] {
            let next = format!("{prefix} fun b() {{}}");
            assert_eq!(key("old", &next), key("new", &next), "{prefix}");
            assert_ne!(key("old", &next), key("old", "fun b() {}"), "{prefix}");
        }
        for tail in [".trim()", "+ more", "publicity fun b() {}", "infix other", "@A call()", "@A("] {
            assert_ne!(key("old", tail), key("new", tail), "{tail}");
        }
    }

    #[test]
    fn body_fingerprints_keep_names_and_declarations() {
        let key = |s: &str| shape::metro_bodies(s.as_bytes());
        for (a, b) in [
            ("fun value(): Int = 1", "fun value(): Int = 200"),
            (
                "fun value(): Int { return 0 }",
                "fun value(): Int { return 1 }",
            ),
            (
                "fun text(): String = \"one\"",
                "fun text(): String = \"two\"",
            ),
            (
                "fun ready(): Boolean = false",
                "fun ready(): Boolean = true",
            ),
            (
                "fun calc(x: Int): Int = x * 2 + 1",
                "fun calc(x: Int): Int = (x + 2) * 3",
            ),
            (
                "fun f(): Int { return 1 + 2 }",
                "fun f(): Int { return 3 + 4 }",
            ),
            (
                r#"fun f(): String = "A" + repo.name()"#,
                r#"fun f(): String = "B" + repo.name()"#,
            ),
            (
                r#"@Composable fun F() { Text("Hi $name") }"#,
                r#"@Composable fun F() { Text("Bye $name") }"#,
            ),
            (
                "fun f() { val a = false; show(a) }",
                "fun f() { val a = true; show(a) }",
            ),
        ] {
            assert!(key(a).is_some(), "{a}");
            assert_eq!(key(a), key(b));
        }
        for s in [
            "fun value() = 1",
            "fun value(): Int = 1\n .inc()",
            "fun value(): Int = 2147483648",
            "fun value(): Int = 1L + 2",
            "fun f() { @Anno(\"one\") val x = 1 }",
            "fun f() { fun nested(s: String = \"one\") {} }",
            "fun f() { println(\"${name.trim()}\") }",
            "inline fun value(): Int = 1",
            "fun value(): String = \"$name\"",
            "fun value(): String = \"a\\tb\"",
            "const val x = 1",
        ] {
            assert_eq!(key(s), None, "{s}");
        }
        for (a, b) in [
            ("fun f(x: Int): Int = x + 1", "fun f(x: Int): Int = x - 1"),
            ("fun f(x: Int): Int = x + 1", "fun f(x: Int): Int = 1 + 1"),
            (
                r#"fun f() { Text("Hi $name") }"#,
                r#"fun f() { Text("Hi $other") }"#,
            ),
            (
                r#"fun f() { Text("Hi $name") }"#,
                r#"fun f() { Title("Hi $name") }"#,
            ),
            (
                r#"fun f() { Text("Hi $name") }"#,
                r#"fun f() { Text("Hi") }"#,
            ),
            (
                r#"fun f(s: String = "a") { Text("Hi") }"#,
                r#"fun f(s: String = "b") { Text("Hi") }"#,
            ),
            (
                r#"@Composable fun f() { Text("Hi") }"#,
                r#"fun f() { Text("Hi") }"#,
            ),
        ] {
            assert_ne!(key(a), key(b), "{a} vs {b}");
        }
        let base = key("@Inject class A\nfun f(): Int = 1\nfun g() = foo()");
        assert!(base.is_some());
        assert_ne!(
            base,
            key("@Inject class A\nfun f(): Int = 2\nfun g() = bar()")
        );
        assert_ne!(base, key("class A\nfun f(): Int = 2\nfun g() = foo()"));
    }

    #[test]
    fn reference_edits_preserve_the_rest_of_the_body() {
        let change = |a: &str, b: &str| {
            substitutions(
                &shape::metro_bodies(a.as_bytes())?,
                &shape::metro_bodies(b.as_bytes())?,
            )
            .map(|(_, pairs)| pairs)
        };
        assert_eq!(
            change(
                "fun f(): String = x.trim()",
                "fun f(): String = x.uppercase()"
            ),
            Some(Changes::from([("trim".into(), "uppercase".into())]))
        );
        assert_eq!(
            change("fun f(): String = p.first", "fun f(): String = p.last"),
            Some(Changes::from([("first".into(), "last".into())]))
        );
        assert_eq!(
            change("fun f() { a(); a() }", "fun f() { b(); b() }"),
            Some(Changes::from([("a".into(), "b".into())]))
        );
        assert_eq!(
            change("fun f() { a(); a() }", "fun f() { b(); c() }")
                .unwrap()
                .len(),
            2
        );
        for (a, b) in [
            ("fun f() { a(1) }", "fun f() { b(2) }"),
            ("fun f() { a() }", "fun f() { a(); b() }"),
            ("fun f() { x.a() }", "fun f() { y.b() }"),
            ("fun f() { a() }", "fun g() { b() }"),
            ("fun f() = a()", "fun f() = b()"),
            ("inline fun f() { a() }", "inline fun f() { b() }"),
        ] {
            assert_eq!(change(a, b), None, "{a} vs {b}");
        }
    }

    #[test]
    fn explicit_imports_follow_only_direct_calls() {
        let diff = |a: &str, b: &str| {
            let key = |s: &str| {
                shape::metro_bodies(format!("// header\npackage sample\n\n{s}").as_bytes())
            };
            substitutions(&key(a)?, &key(b)?)
        };
        let call = "import one.display\n\nfun screen() { display() }";
        assert_eq!(
            diff(call, "import two.display\n\nfun screen() { display() }"),
            Some((
                "sample".into(),
                Changes::from([("one.display".into(), "two.display".into())])
            ))
        );
        assert!(diff(call, "fun screen() { local() }").is_some());
        let alias = "import one.show as display\nfun screen() { display() }";
        assert!(diff(call, alias).is_some());
        assert!(diff(alias, "import one.*\nfun screen() { show() }").is_some());
        assert!(
            diff(
                "import one.*\nfun f() { show() }",
                "import two.*\nfun f() { show() }"
            )
            .is_some()
        );
        for (import, body) in [
            ("one.*", "import one.*\nfun screen() { display() }"),
            ("one.*", "@Inject class A\nfun screen() { display() }"),
            ("one.show as display", "fun screen() { obj.display() }"),
            (
                "one.show as display",
                "fun screen() { display(); println(::display) }",
            ),
            ("one.plus as display", "fun screen() { display() }"),
            ("one.show as plus", "fun screen() { plus() }"),
            ("one.display", "fun screen() { obj.display() }"),
            (
                "one.display",
                "fun screen(x: String = display()) { display() }",
            ),
            (
                "one.display",
                "fun screen() { display(); println(::display) }",
            ),
            ("one.Model", "fun screen(x: Model) { Model() }"),
            ("one.plus", "fun screen() { plus() }"),
            (
                "dev.zacsweers.metro.createGraph",
                "fun screen() { createGraph() }",
            ),
        ] {
            let old = format!("import {import}\n{body}");
            let new = old.replacen("import ", "import other.", 1);
            assert!(diff(&old, &new).is_none(), "{old}");
        }
    }

    #[test]
    fn multiple_sources_require_a_complete_proof() {
        let mut previous = Rec::default();
        previous.files.insert("a.kt".into(), "old".into());
        previous.files.insert("b.kt".into(), "old".into());
        previous.gives = vec!["a:p,f".into(), "b:p,g".into(), "state".into()];
        let mut next = previous.clone();
        next.files.values_mut().for_each(|v| *v = "new".into());
        let keys = ["a:p,h".into(), "b:p,j".into()];
        assert_eq!(eligible(&previous, &next, &keys).unwrap().files.len(), 2);
        assert!(eligible(&previous, &next, &["a:p,h".into(), "x:p,j".into()]).is_none());
    }

    #[test]
    fn reuse_needs_the_same_sources_settings_and_ordered_dependencies() {
        let mut old = Rec::default();
        old.files.insert("file.kt".into(), "one".into());
        old.compiled = vec!["a".into(), "b".into()];
        old.gives = vec!["literal".into(), "state".into()];
        let mut next = old.clone();
        next.files.insert("file.kt".into(), "two".into());
        let ok = |r: &Rec| eligible(&old, r, &["literal".into()]).is_some();
        assert!(ok(&next));
        assert!(eligible(&old, &next, &["other".into()]).is_none());
        let mut bad = next.clone();
        bad.compiled.reverse();
        assert!(!ok(&bad));
        bad = next.clone();
        bad.key = "changed".into();
        assert!(!ok(&bad));
        bad = next.clone();
        bad.saw.push(("lib".into(), Ver::default()));
        assert!(!ok(&bad));
        next.files.insert("generated.kt".into(), "extra".into());
        assert!(!ok(&next));
    }
}
