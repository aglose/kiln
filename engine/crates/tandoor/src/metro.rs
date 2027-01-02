//! Kotlin attaches plugin reads without a location to every compiled source.
//! Partial compilation can omit those reads when the graph lives elsewhere.
use crate::{
    engine::{Engine, Rec, Res, Ver},
    files::remove,
    shape,
    worker::{Answer, Msg, Note},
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
    // Keep old rows for the ABI reader check on isolated local edits.
    local: Option<crate::lookups::Rows>,
    // The exact classpath the previous lookup rows described, and all
    // sources reading a changed package member in that classpath.
    dependency: Option<Dependency>,
}

#[derive(Debug, PartialEq)]
struct Dependency {
    classpath: String,
    readers: Vec<String>,
    interfaces: HashSet<String>,
}

// This sidecar is covered by the IC tree digest and exact local history.
// Portable actions never include IC. Each accepted compile replaces the
// previous set, including when warnings were fixed or the trial retried.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Local {
    warnings: Vec<String>,
    classpath: String,
    pub deferred: Option<String>,
    // The changed source and its last accepted digest, before adding
    // witnesses or delegated interfaces to the compiler input.
    #[serde(skip)]
    single: Option<(String, String)>,
}

impl Local {
    fn classpath(r: &Rec) -> String {
        crate::engine::hash(std::iter::once(&r.key)
            .chain(r.saw.iter().flat_map(|(id, v)| [id, &v.all])))
    }

    pub fn read(at: &Path, old: &Rec, modified: &[String]) -> Option<Self> {
        let mut state: Self = serde_json::from_slice(&fs::read(at.join("ic/metro-local.json")).ok()?).ok()?;
        // A lookup skip can advance old.saw without compiling the wrappers.
        // Compare full dependency versions with the last actual compilation.
        if let [file] = modified {
            if file.ends_with(".kt") && state.classpath == Self::classpath(old)
                && state.deferred.as_ref().is_none_or(|p| p == file) {
                state.single = old.files.get(file).map(|digest| (file.clone(), digest.clone()));
            }
        }
        Some(state)
    }

    pub fn save(at: &Path, r: &Rec, answer: &Answer) -> bool {
        let state = Self {
            warnings: answer.notes.iter().filter(|n| !n.error && n.text.starts_with("file://"))
                .map(|n| n.text.clone()).collect(),
            classpath: Self::classpath(r),
            deferred: answer.msg.get("isolated-source").map(String::from),
            single: None,
        };
        serde_json::to_vec(&state).is_ok_and(|bytes|
            crate::files::put(&at.join("ic/metro-local.json"), &bytes).is_ok())
    }
}

fn replay_warnings(request: &Msg, answer: &mut Answer, previous: Vec<String>) {
    if previous.is_empty() { return; }
    let Some(root) = request.get("root").map(Path::new) else { return };
    let location = |text: &str| crate::Problem::of(root, text).file.map(|f| root.join(f));
    let mut files: HashSet<_> = request.list("source").map(Path::new).collect();
    for file in answer.msg.list("compiled") { files.remove(Path::new(file)); }
    for path in answer.notes.iter().filter_map(|n| location(&n.text)) { files.remove(path.as_path()); }
    for text in previous {
        if location(&text).is_some_and(|file| files.contains(file.as_path())) {
            answer.notes.push(Note { text, error: false });
        }
    }
}

// The fingerprint confines the import to explicit body calls. Restrict
// isolation further to a single import-line substitution. In particular,
// a simultaneous change to a body or a second wildcard must use normal IC.
fn explicit_to_star(text: &str, digest: &str, changes: &Changes) -> bool {
    let mut changes = changes.iter();
    let (Some((from, to)), Some((target, name)), None) =
        (changes.next(), changes.next(), changes.next()) else { return false };
    let Some(scope) = to.strip_prefix('*') else { return false };
    if from != "*" || scope.is_empty() || scope.contains('|') || text.contains('@')
        || *target != format!("{scope}.{name}") { return false; }
    let (_, imports, _) = shape::metro_header(text);
    let star = format!("import {scope}.*");
    if !imports.lines().filter(|l| l.ends_with(".*")).eq([star.as_str()]) { return false; }
    let old = text.replacen(&format!("\n{star}\n"), &format!("\nimport {target}\n"), 1);
    &blake3::hash(old.as_bytes()).to_hex()[..32] == digest
}

// The fingerprint records qualified imports only for calls confined to a
// body. A changed target or a wildcard can affect declarations elsewhere.
fn same_target_alias(changes: &Changes) -> bool {
    let Some((before, after)) = changes.first().filter(|_| changes.len() == 1) else { return false };
    fn target(s: &str) -> &str { s.split_once(" as ").map_or(s, |(path, _)| path) }
    before != after && target(before).contains('.') && target(before) == target(after)
}

// Kotlin 2.4.21 adds the previous plugin sources to every round and deletes
// their outputs. After verifying the entire IC tree, keep the table and its
// outputs together for one unannotated body. An alias also needs independent
// evidence for omitted shared reads. Hand Kotlin one more unannotated source
// without passing it off to Names as an actual edit.
fn isolation<'a>(at: &Path, request: &'a Msg, edit: &'a Edit, last: &Local) -> Option<Vec<&'a str>> {
    if let Some(outside) = &edit.outside {
        if let Some(dep) = &outside.dependency {
            // A previous lookup skip can advance the recorded dependency
            // versions without updating Kotlin's classpath snapshot.
            if last.classpath != dep.classpath || request.get("libs-same") != Some("false")
                || request.get("removed").is_some()
                || !request.list("modified").filter(|p| !dep.interfaces.contains(*p)).eq(outside.witnesses.iter().map(String::as_str))
            { return None; }
            // Kotlin adds affected callers from its classpath diff. Require
            // an exact match with the independent per-file lookup index.
            return Some(outside.witnesses.iter().chain(&dep.readers).map(String::as_str).collect());
        }
        // Only a single source change against the last *compiled* classpath
        // permits us to leave generated wrappers and their interfaces alone.
        let (file, _) = last.single.as_ref()?;
        if outside.local.is_none() || request.get("libs-same") != Some("true")
            || request.get("removed").is_some() { return None; }
        let roots: Vec<_> = request.list("modified").filter(|p|
            *p == file || outside.witnesses.iter().any(|w| w == *p)).collect();
        return (roots.len() == outside.witnesses.len() + 1).then_some(roots);
    }
    if request.get("libs-same") != Some("true")
        || request.get("removed").is_some() { return None; }
    let (edited, digest) = last.single.as_ref()?;
    let file = request.list("modified").find(|p| *p == edited)?;
    let text = fs::read_to_string(file).ok()?;
    if !plain_source(&text) { return None; }
    if edit.files.is_empty() {
        return request.list("modified").eq([file]).then_some(vec![file]);
    }
    let [(path, _, changes)] = edit.files.as_slice() else { return None; };
    if file != path || !(same_target_alias(changes) && request.list("modified").eq([file])
        || explicit_to_star(&text, digest, changes)) { return None; }
    Some(vec![file, witness_for(at, request, file)?])
}

// Metro lowers createGraph and createGraphFactory differently when the
// graph is binary instead of source (Factory.Impl.INSTANCE vs Companion).
// The lookup rows and ABI can be identical. An alias still names the
// intrinsic in its import, and a star import leaves it at the call site.
fn graph_caller(text: &str) -> bool {
    text.contains("createGraph")
}

// Re-emitting a handwritten delegate against binary interfaces may
// reorder methods without changing the ABI or lookup rows.
fn plain_source(text: &str) -> bool {
    !graph_caller(text) && !text.contains('@') && (!text.contains("by") || shape::delegates(text).is_some_and(|d| d.is_empty()))
}

fn witness_for<'a>(at: &Path, request: &'a Msg, file: &str) -> Option<&'a str> {
    let rows = crate::lookups::raw_rows(&fs::read(at.join("names")).ok()?).ok()?;
    let mut choices: Vec<_> = request.list("source").filter_map(|f| {
        let row = rows.get(f)?.as_ref()?;
        (f != file && f.ends_with(".kt") && !Path::new(f).starts_with(at) && !row.is_empty()
            && !request.list("modified").any(|p| p == f))
            .then_some((row.len(), f))
    }).collect();
    choices.sort_unstable();
    let (_, witness) = choices.into_iter().find(|&(_, f)| {
        fs::read_to_string(f).is_ok_and(|s| plain_source(&s))
    })?;
    Some(witness)
}

fn only_modified(expected: &[&str], answer: &Msg) -> bool {
    answer.get("rounds") == Some("1") && answer.list("round-size").eq([expected.len().to_string()])
        && answer.list("compiled").count() == expected.len()
        && expected.iter().all(|f| answer.list("compiled").any(|s| s == *f))
}

// A graph may inherit a member without an ordinary call to it. Only try
// isolation when the edited file contains just top-level ordinary functions.
// The old and new frames were already checked equal in outside_metro.
fn ordinary_functions(text: &str) -> bool {
    if !plain_source(text) { return false; }
    let Some(header) = text.split_inclusive('\n').next() else { return false };
    shape::frame(header).is_some_and(|empty| shape::frame(text).as_ref() == Some(&empty))
}

fn package_transition(old: &Rec, new: &Rec, edits: &BTreeMap<String, (String, String)>) -> bool {
    if old.saw.len() != new.saw.len() { return false; }
    let mut changed = old.saw.iter().zip(&new.saw).filter(|(a, b)| a != b);
    let Some(((id, before), (next, after))) = changed.next() else { return false; };
    id == next && changed.next().is_none() && edits.get(id).is_some_and(|(a, b)|
        !a.is_empty() && !b.is_empty() && a == &before.all && b == &after.all && a != b)
}

// Before parking a dependency consumer's plugin table, require complete
// coverage and ordinary source-only callers. A generated or annotated caller
// can itself alter the graph. We only accept a single package member here.
fn package_readers(rows: &crate::lookups::Rows, new: &Rec, names: &HashSet<u64>) -> Option<Vec<String>> {
    if names.len() != 1 { return None; }
    let hash = names.iter().next()?;
    let mut readers = Vec::new();
    for (file, row) in rows {
        if !row.as_ref()?.contains(hash) { continue; }
        if !new.frames.contains_key(file) { return None; }
        let text = fs::read_to_string(file).ok()?;
        if &blake3::hash(text.as_bytes()).to_hex()[..32] != new.files.get(file)?
            || !ordinary_functions(&text) || text.contains("inline") { return None; }
        readers.push(file.clone());
    }
    (!readers.is_empty()).then_some(readers)
}

/// What to compile in a mixed KMP target after package members of a
/// dependency changed: the edited sources and all that read one of the changed
/// names. Each has to be a common file that uses them only inside of ordinary
/// bodies, so what Metro takes from it stays the same. A platform row can hold
/// Metro's unlocated reads and always needs the whole target.
pub fn fragment_readers(at: &Path, common: &Path, new: &Rec, edited: &[String], diff: &crate::engine::NameDiff) -> Option<Vec<String>> {
    let rows = crate::lookups::raw_rows(&fs::read(at.join("names")).ok()?).ok()?;
    readers(&rows, common, new, edited, diff, &diff.members)
}

fn readers(rows: &crate::lookups::Rows, common: &Path, new: &Rec, edited: &[String], names: &HashSet<u64>,
    members: &std::collections::BTreeSet<String>) -> Option<Vec<String>> {
    if rows.values().any(Option::is_none) { return None; }
    let mut files: Vec<String> = rows.iter().filter(|(_, row)| row.iter().flatten().any(|h| names.contains(h)))
        .map(|x| x.0).chain(edited).cloned().collect();
    files.sort_unstable();
    files.dedup();
    let ordinary = |file: &String| {
        let text = fs::read_to_string(file).ok()?;
        (Path::new(file).starts_with(common) && &blake3::hash(text.as_bytes()).to_hex()[..32] == new.files.get(file)?
            && shape::metro_fragment_frame(&text).is_some() && shape::only_in_bodies(&text, members)).then_some(())
    };
    (!files.is_empty() && files.iter().all(|f| ordinary(f).is_some())).then_some(files)
}

// plain_readers requires every affected source to have been compiled.
// Replay prior warnings only for other, known sources. An unrecognized
// warning location or one on a changed input forces a fresh compile.
fn unaffected_warnings(request: &Msg, answer: &Msg, notes: &[String]) -> bool {
    if notes.is_empty() { return true; }
    let Some(root) = request.get("root").map(Path::new) else { return false };
    let mut unaffected: HashSet<_> = request.list("source").map(Path::new).collect();
    for p in answer.list("compiled") { unaffected.remove(Path::new(p)); }
    notes.iter().all(|note| crate::Problem::of(root, note).file
        .is_some_and(|p| unaffected.contains(root.join(p).as_path())))
}

// Every caller recompiled by Kotlin must itself be plain. The previous
// plugin table cannot cover a newly emitted annotation or graph. Independently
// check the old lookup rows so a caller skipped by IC cannot hide a change.
fn plain_readers(roots: &[&str], answer: &Msg, outside: &Outside, diff: &HashSet<u64>) -> bool {
    let Some(rows) = &outside.local else { return false };
    // The last round contains the earlier roots again. The worker sends
    // one distinct path per file across all rounds.
    let compiled: HashSet<&str> = answer.list("compiled").collect();
    let counts: Option<Vec<usize>> = answer.list("round-size").map(|s| s.parse().ok()).collect();
    let Some(counts) = counts else { return false };
    if counts.is_empty() || answer.get("rounds").and_then(|s| s.parse().ok()) != Some(counts.len())
        || counts[0] != roots.len()
        || counts.iter().any(|&n| n == 0 || n > compiled.len())
        || counts.last() != Some(&compiled.len())
        || !roots.iter().all(|f| compiled.contains(f)) { return false; }
    if !compiled.iter().all(|&p| p.ends_with(".kt") && rows.contains_key(p)) { return false; }
    for (path, row) in rows {
        let Some(row) = row else { return false };
        let affected = diff.iter().any(|h| row.binary_search_by_key(&(*h as i64), |x| *x as i64).is_ok());
        if !compiled.contains(path.as_str()) {
            if affected { return false; }
            continue;
        }
        // A witness is already known to be unannotated and unchanged. If
        // it also reads a changed name, check it like any other caller.
        if !affected && outside.witnesses.contains(path) { continue; }
        if !fs::read_to_string(path).is_ok_and(|text| ordinary_functions(&text)) { return false; }
    }
    true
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

// Invert a single no-argument safe call. A second occurrence, an import
// change or any other edit must not be authorized by the same fingerprint.
fn safe_call(text: &str, digest: &str, changes: &Changes) -> bool {
    let Some((from, to)) = changes.first().filter(|_| changes.len() == 1) else { return false };
    if ![from, to].iter().all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) {
        return false;
    }
    let after = format!("?.{to}()");
    text.match_indices(&after).take(16).any(|(i, _)| {
        let mut hash = blake3::Hasher::new();
        hash.update(&text.as_bytes()[..i + 2]);
        hash.update(from.as_bytes());
        hash.update(&text.as_bytes()[i + 2 + to.len()..]);
        &hash.finalize().to_hex()[..32] == digest
    })
}

// Try an annotated, ordinary expression-body edit outside the live IC
// caches. Compare every emitted sibling with the previous whole build.
fn isolated_body(
    at: &Path, request: &Msg, worker: &crate::worker::Compiler, last: &Local,
    edit: &Edit, attempted: &mut bool,
) -> Res<Option<Answer>> {
    let Some((file, digest)) = &last.single else { return Ok(None) };
    let Some(stem) = Path::new(file).file_stem().and_then(|s| s.to_str()) else { return Ok(None) };
    if request.get("libs-same") != Some("true") || file.contains([',', ':'])
        || at.to_string_lossy().contains([',', ':']) || Path::new(file).starts_with(at)
        || !stem.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    { return Ok(None); }
    if !fs::metadata(file).is_ok_and(|m| m.len() <= 65536) { return Ok(None); }
    let Ok(text) = fs::read_to_string(file) else { return Ok(None) };
    if !unaffected_warnings(request, &Msg::default().with("compiled", file), &last.warnings) { return Ok(None); }
    let (package, _, _) = shape::metro_header(&text);
    if package.is_empty() || !text.contains('@') || text.contains("inline")
        || (text.contains("by") && !shape::delegates(&text).is_some_and(|d| d.is_empty())) { return Ok(None); }
    let witness = match edit.files.as_slice() {
        [] if text.contains("(): String = \"") => None,
        [(path, _, changes)] if path == file && request.list("modified").eq([file.as_str()])
            && safe_call(&text, digest, changes) => {
                let Some(other) = witness_for(at, request, file) else { return Ok(None) };
                Some(other)
            }
        _ => return Ok(None),
    };
    let temp = at.join(format!(".single-{}", crate::files::unique()));
    let classes = at.join("kotlin");
    let shadow = temp.join("classpath");
    let out = temp.join("out");
    let package = std::path::PathBuf::from(package.replace('.', "/"));
    let mut removed = Vec::new();
    let source_name = format!("{stem}.kt");
    let trial = (|| {
        // A source can conflict with its own previous Metro factory.
        // Hide the entire owner family, and require every sibling back.
        // Mirror only the path down to the edited package. The temporary
        // classpath is read-only. Link unrelated package trees as a unit
        // without touching the ctime of any previously compiled class.
        let root = fs::canonicalize(&classes).ok()?;
        let mut dir = std::path::PathBuf::new();
        loop {
            fs::create_dir_all(shadow.join(&dir)).ok()?;
            let mut next = None;
            for entry in fs::read_dir(root.join(&dir)).ok()? {
                let entry = entry.ok()?;
                let path = dir.join(entry.file_name());
                let kind = entry.file_type().ok()?;
                if kind.is_dir() && package.starts_with(&path) {
                    next = Some(path);
                    continue;
                }
                if !kind.is_dir() && !kind.is_file() { return None; }
                // A second declaration need not share the file name. A
                // false match is safe because it too must be re-emitted.
                if dir == package && path.extension().is_some_and(|s| s == "class")
                    && (path.file_name()?.to_str()?.strip_prefix(stem)
                        .is_some_and(|suffix| suffix == ".class" || suffix.starts_with('$'))
                        || memchr::memmem::find(&fs::read(entry.path()).ok()?, source_name.as_bytes()).is_some()) {
                    removed.push(path);
                    continue;
                }
                std::os::unix::fs::symlink(entry.path(), shadow.join(path)).ok()?;
            }
            if dir == package { break; }
            dir = next?;
        }
        if removed.is_empty() { return None; }
        let mut single = Msg::default().with("lib", crate::engine::s(&shadow));
        single.0.extend(request.0.iter().filter(|(k, _)| !matches!(k.as_str(),
            "ic" | "changes" | "snapshot" | "modified" | "removed" | "names" |
            "libs-same" | "source" | "out" | "fanout" | "verify-metro")).cloned());
        single = single.with("source", file).with("out", crate::engine::s(&out))
            .all("source", request.list("source").filter(|f| f.ends_with(".java")))
            .with("arg", format!("-Xfriend-paths={}", shadow.display()));
        let names = temp.join("names");
        if let Some(other) = witness {
            // Kotlin 2.4 reports reads through the IC tracker. Use a fresh
            // disposable cache and verify against a copy of the full ledger.
            fs::copy(at.join("names"), &names).ok()?;
            single = single.with("source", other).with("modified", file)
                .with("ic", crate::engine::s(&temp.join("ic"))).with("changes", "unknown")
                .all("snapshot", request.list("snapshot"))
                .with("names", crate::engine::s(&names)).with("verify-metro", "true")
                .all("ledger-source", request.list("source")).with("verify-readers", "true").with("fanout", "true");
        }
        *attempted = true;
        let mut answer = worker.call(single).ok()?;
        let rows = if let Some(other) = witness {
            if answer.msg.get("metro-verified") != Some("true") || !only_modified(&[file, other], &answer.msg)
                || answer.notes.iter().any(|n| n.error) { return None; }
            Some(fs::read(&names).ok()?)
        } else {
            if !answer.notes.is_empty() { return None; }
            answer.msg = answer.msg.with("compiled", file);
            None
        };
        if !unaffected_warnings(request, &answer.msg, &last.warnings)
            || removed.iter().any(|p| !out.join(p).is_file()) { return None; }
        let (dest, bytes) = crate::kotlin_history::edit::verified_class(&out, &classes, |old, new|
            witness.is_some() || shape::metro_string_edit(&text, digest, old, new))?;
        if !removed.iter().any(|p| classes.join(p) == dest) { return None; }
        if witness.is_some() {
            // The safe call may change bytecode, but it must not disturb
            // another method or reorder generated members in the same class.
            let new = out.join(dest.strip_prefix(&classes).ok()?);
            let check = Msg::step("method-edit")
                .all("compiler", request.list("compiler")).all("plugin", request.list("plugin"))
                .with("before", crate::engine::s(&dest)).with("after", crate::engine::s(&new));
            if worker.call(check).ok()?.msg.get("one-method") != Some("true") { return None; }
        }
        answer.msg = answer.msg.with("isolated-source", file).with("isolated-root", file);
        if let Some(other) = witness { answer.msg = answer.msg.with("isolated-root", other); }
        Some((dest, bytes, rows, answer))
    })();
    remove(&temp)?;
    let Some((dest, bytes, rows, answer)) = trial else { return Ok(None) };
    crate::files::put(&dest, &bytes)?;
    if let Some(rows) = rows { crate::files::put(&at.join("names"), &rows)?; }
    Ok(Some(answer))
}

impl Engine {
    /// The same sources, with changes in ordinary functions only, and
    /// dependencies in which no name changed that a plugin may have read.
    pub fn outside_metro(&self, at: &Path, old: &Rec, new: &Rec, delegation: &crate::ksp::Delegation) -> Res<Option<Edit>> {
        let changed: Vec<&String> = new.files.iter().filter(|(f, h)| old.files.get(*f) != Some(*h)).map(|x| x.0).collect();
        if old.key != new.key || !old.files.keys().eq(new.files.keys())
            || !old.saw.iter().map(|(id, _)| id).eq(new.saw.iter().map(|(id, _)| id))
            || old.saw.iter().chain(&new.saw).any(|(_, v)| v.snap.is_empty())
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
        // A witness must not introduce generated code or re-emit an
        // intrinsic against a binary graph.
        let plain = |required| calm.iter().filter_map(|&(_, file, row, already_needed)| {
            if already_needed != required { return None; }
            let text = fs::read_to_string(file).ok()?;
            if !plain_source(&text) { return None; }
            Some((file.as_str(), row))
        }).take(2).collect::<Vec<_>>();
        // A trial without generated wrappers should not compile their
        // interfaces as witnesses. Choose independent witnesses instead.
        let extra = plain(false);
        let eligible = changed.len() == 1 && old.saw == new.saw && old.compiled == new.compiled
            && !delegated.contains(changed[0]) && !extra.is_empty()
            && fs::read_to_string(changed[0]).is_ok_and(|s| ordinary_functions(&s));
        // A package-only ABI delta does not rule out a simultaneous
        // reordering of interface methods. For delegated consumers require
        // evidence of exactly one verified upstream top-level function edit.
        let dependency = if changed.is_empty() && old.compiled != new.compiled && diff.package_only
            && !extra.is_empty() && (delegation.is_empty()
                || package_transition(old, new, &self.package_edits.lock().unwrap())) {
            package_readers(&rows, new, diff).map(|readers| Dependency {
                classpath: Local::classpath(old), readers, interfaces: interfaces.into_iter().cloned().collect(),
            })
        } else { None };
        let required = if eligible || dependency.is_some() { vec![] } else { plain(true) };
        let witnesses = witnesses(&every, &required, &extra);
        if witnesses.is_empty() { return Ok(None); }
        let local = eligible.then_some(rows);
        Ok(Some(Edit { files: vec![], outside: Some(Outside { every, witnesses, local, dependency }) }))
    }

    /// In KMP, unlocated Metro reads can occur only in the platform
    /// fragment. Intersecting all rows would miss them. Require exactly the
    /// fresh common rows asked for with no change to graph contributions, and
    /// reject a changed name read anywhere in the previous whole module.
    pub fn metro_fragment_compile(&self, at: &Path, step: &str, request: &Msg) -> Option<(Answer, String)> {
        let files: Vec<&str> = request.list("modified").collect();
        let previous = self.ver(step)?;
        let rows = crate::lookups::raw_rows(&fs::read(at.join("names")).ok()?).ok()?;
        let old = |file: &str| rows.get(file)?.as_ref().filter(|row| !row.is_empty());
        if files.is_empty() || files.iter().any(|f| old(f).is_none()) || rows.values().any(Option::is_none) { return None; }
        let mut attempt = request.clone().with("verify-readers", "true");
        if attempt.get("fanout").is_none() { attempt = attempt.with("fanout", "true"); }
        // As for isolated JVM signatures, keep the contribution table of
        // the whole compile. The caller discards the entire IC directory on
        // any failure, including a compiler rebuild that removes the backup.
        let plugins = at.join("ic/caches-jvm/compilerPluginFiles");
        let saved = at.join("ic/previous-compilerPluginFiles");
        if !plugins.join("sources-referenced-by-plugins.tab").is_file() || saved.exists() { return None; }
        fs::rename(&plugins, &saved).ok()?;
        let answer = self.worker().ok()?.call(attempt).ok()?;
        remove(&plugins).ok()?;
        fs::rename(&saved, &plugins).ok()?;
        if !answer.notes.is_empty() || !only_modified(&files, &answer.msg)
            || !answer.msg.list("fragment-tracked").eq(files.iter().copied()) { return None; }
        // Other files keep their annotations and imports in the source frame.
        for file in files {
            let text = fs::read_to_string(file).ok()?;
            if text.contains('@') && shape::metro_fragment(&text).is_some()
                && (!old(file)?.contains(&crate::reach::hash("kotlin", "Suppress"))
                    || !answer.msg.list("fragment-suppress").any(|f| f == file)) { return None; }
        }

        let tools = Msg::default().all("compiler", request.list("compiler")).all("plugin", request.list("plugin"));
        let snap = self.snapshot(&at.join("kotlin"), &tools).ok()?;
        if snap != previous.snap {
            let one = |snap: &str| [(step.to_owned(), Ver { snap: snap.into(), ..Default::default() })];
            let diff = self.changed_names(&one(&previous.snap), &one(&snap), &tools).ok()?;
            let diff = diff.get()?.as_ref().ok()?;
            if !diff.package_only || rows.values().flatten().flatten().any(|h| diff.contains(h)) { return None; }
        }
        Some((answer, snap))
    }

    /// The caller owns the busy marker. Nothing is indexed, cached or made
    /// available to downstream steps until this check or the retry succeeds.
    pub fn metro_compile(
        &self,
        at: &Path,
        request: Msg,
        edit: Edit,
        why: &mut String,
        version: &str,
        local: Option<Local>,
    ) -> Res<(Answer, Option<String>)> {
        // Never compile a graph caller alone, even as an ordinary body
        // edit. Kotlin can also pull one in later as an implicit reader.
        let safe = |file: &str| fs::read_to_string(file).is_ok_and(|s| !graph_caller(&s));
        if !request.list("modified").all(safe) {
            return self.retry_metro(at, request, why);
        }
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
        let refresh = local.as_ref().is_some_and(|l| l.deferred.is_some());
        let mut attempted = false;
        if let Some(last) = local.as_ref().filter(|_| edit.outside.is_none()) {
            if let Some(mut answer) = isolated_body(at, &attempt, &worker, last, &edit, &mut attempted)? {
                drop(worker);
                let tools = Msg::default().all("compiler", request.list("compiler"))
                    .all("plugin", request.list("plugin"));
                let snap = self.snapshot(&at.join("kotlin"), &tools)?;
                if self.ver(version).is_none_or(|old| old.snap != snap) {
                    return self.retry_metro(at, request, why);
                }
                replay_warnings(&request, &mut answer, last.warnings.clone());
                self.publish_warnings(&answer);
                why.push_str(if edit.files.is_empty() {
                    ", incremental Kotlin for Metro body edit, compiled isolated string literal"
                } else {
                    ", incremental Kotlin for Metro reference change, compiled isolated call"
                });
                return Ok((answer, Some(snap)));
            }
        }
        if attempted { why.push_str(", isolated body check declined"); }
        let planned = local.as_ref().filter(|_| !refresh
            && plugins.join("sources-referenced-by-plugins.tab").is_file()
            && !saved.exists()).and_then(|last| isolation(at, &request, &edit, last))
            .filter(|_| fs::rename(&plugins, &saved).is_ok());
        let previous = local.map(|last| last.warnings);
        let isolated = planned.is_some();
        // Remove extra interface roots only after isolation succeeds.
        // A failed setup must run ordinary IC with the complete request.
        let roots = request.list("modified").filter(|p| planned.as_ref()
            .is_none_or(|files| files.contains(p))).collect::<Vec<_>>();
        if isolated {
            attempt.0.retain(|(k, p)| k != "modified" || roots.contains(&p.as_str()));
            if edit.outside.is_some() || edit.files.iter().flat_map(|(_, _, c)| c)
                .any(|(from, to)| from.starts_with('*') || to.starts_with('*')) {
                attempt = attempt.with("verify-readers", "true");
            }
        }
        if let (None, Some([_, witness])) = (&edit.outside, planned.as_deref()) {
            attempt = attempt.with("alias-witness", *witness);
        }
        // Ordinary IC can also skip files that previously emitted warnings.
        let carry = refresh || previous.as_ref().is_some_and(|notes| !notes.is_empty());
        if (isolated || carry) && attempt.get("fanout").is_none() {
            attempt = attempt.with("fanout", "true");
        }
        check_abi |= isolated;
        let result = worker.call(attempt);
        drop(worker);
        // Kotlin may itself fall back to rebuilding and clear the entire IC
        // directory. If the old table is lost, discard the trial and all its
        // caches below. The compiling marker stays set throughout.
        let restored = !isolated || (remove(&plugins).is_ok() && fs::rename(&saved, &plugins).is_ok());
        if !isolated && result.as_ref().is_ok_and(|a| crate::ksp::late_delegation(at, &a.msg)) {
            why.push_str(", full compilation after Kotlin delegation check");
            return self.retry_kotlin(at, request).map(|answer| (answer, None));
        }
        let verified = result.ok().filter(|a| {
            restored && a.msg.list("implicit-source").all(safe)
                && !a.notes.iter().any(|n| n.error) && a.msg.get("metro-verified") == Some("true")
                && (!carry || a.msg.get("compiled").is_some() && roots.iter()
                    .all(|p| a.msg.list("compiled").any(|f| f == *p)))
                && (edit.outside.is_some() || planned.as_deref().is_none_or(|files| only_modified(files, &a.msg)))
        }).map(|mut a| {
            if isolated && roots.len() != request.list("modified").count() {
                a.msg = a.msg.all("isolated-root", roots.iter().copied());
            }
            a
        });
        if let (Some(answer), Some(outside)) = (&verified, &edit.outside) {
            // Whatever changed in the module's own declarations must be out of Metro's sight as well.
            let tools = Msg::default().all("compiler", request.list("compiler")).all("plugin", request.list("plugin"));
            if let Some(old) = self.ver(version) {
                let snap = self.snapshot(&at.join("kotlin"), &tools)?;
                let one = |snap: &str| [(version.to_string(), Ver { snap: snap.into(), ..Default::default() })];
                let diff = self.changed_names(&one(&old.snap), &one(&snap), &tools)?;
                let diff = diff.get().unwrap().as_ref().map_err(String::clone)?;
                let readers_ok = planned.as_deref().is_none_or(|files| {
                    if outside.dependency.is_some() {
                        snap == old.snap && only_modified(files, &answer.msg)
                    } else {
                        plain_readers(&roots, &answer.msg, outside, diff)
                    }
                });
                if diff.is_disjoint(&outside.every) && readers_ok && (!isolated
                    || previous.as_ref().is_some_and(|notes| unaffected_warnings(&request, &answer.msg, notes))) {
                    let mut answer = verified.unwrap();
                    if let Some(notes) = previous { replay_warnings(&request, &mut answer, notes); }
                    self.publish_warnings(&answer);
                    why.push_str(", incremental Kotlin for an edit outside Metro");
                    if isolated {
                        why.push_str(", reused unchanged contributions");
                        if outside.local.is_some() && diff.package_only && diff.len() == 1 {
                            answer.msg = answer.msg.with("package-before", old.all);
                        }
                    }
                    return Ok((answer, Some(snap)));
                }
            }
        } else if let Some(mut answer) = verified {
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
                if let Some(notes) = previous { replay_warnings(&request, &mut answer, notes); }
                // Publish diagnostics only once the entire batch is accepted.
                self.publish_warnings(&answer);
                // Record the extra compiler root only after both proofs passed.
                if let Some([_, witness]) = planned.as_deref() {
                    answer.msg = answer.msg.with("alias-witness", *witness);
                }
                why.push_str(if isolated && !edit.files.is_empty() {
                    ", incremental Kotlin for Metro reference change, reused unchanged contributions"
                } else if isolated {
                    ", incremental Kotlin for Metro body edit, reused unchanged contributions"
                } else if edit.files.is_empty() {
                    ", incremental Kotlin for Metro body edit"
                } else {
                    ", incremental Kotlin for Metro reference change"
                });
                return Ok((answer, checked));
            }
        }
        self.retry_metro(at, request, why)
    }

    fn retry_metro(&self, at: &Path, request: Msg, why: &mut String) -> Res<(Answer, Option<String>)> {
        why.push_str(", full compilation after Metro lookup check");
        self.retry_kotlin(at, request).map(|answer| (answer, None))
    }

    pub(crate) fn retry_kotlin(&self, at: &Path, mut request: Msg) -> Res<Answer> {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Ver;

    #[test]
    fn a_changed_dependency_names_only_ordinary_common_readers() {
        let root = std::env::temp_dir().join(crate::files::unique());
        let common = root.join("common");
        fs::create_dir_all(&common).unwrap();
        let mut new = Rec::default();
        let mut file = |path: std::path::PathBuf, text: &str| {
            fs::write(&path, text).unwrap();
            let path = crate::engine::s(&path);
            new.files.insert(path.clone(), blake3::hash(text.as_bytes()).to_hex()[..32].to_string());
            path
        };
        let plain = file(common.join("Plain.kt"), "package a\nfun read(): Int = b.value()\n");
        let model = file(common.join("Model.kt"), "package a\nimport b.value\nimport x.Inject\n@Inject class Model(val c: C) { fun read(): Int { return value() } }\n");
        let graph = file(common.join("Graph.kt"), "package a\nimport b.value\n@Provides fun read() = value()\n");
        let inferred = file(common.join("Inferred.kt"), "package a\nfun next() = b.value()\n");
        let platform = file(root.join("Platform.kt"), "package a\nfun other(): Int = b.value()\n");
        let changed = HashSet::from([7]);
        let members = std::collections::BTreeSet::from(["value".to_owned()]);
        let only = |rows: &[(&String, Option<Vec<u64>>)], edited: &[&String], new: &Rec| {
            let rows = rows.iter().map(|(f, row)| ((*f).clone(), row.clone())).collect();
            readers(&rows, &common, new, &edited.iter().map(|f| (*f).clone()).collect::<Vec<_>>(), &changed, &members)
        };
        let (reads, calm) = (Some(vec![1, 7]), Some(vec![1]));
        assert_eq!(only(&[(&plain, reads.clone()), (&graph, calm.clone()), (&platform, calm.clone())], &[], &new), Some(vec![plain.clone()]));
        let both = Some(vec![model.clone(), plain.clone()]);
        assert_eq!(only(&[(&plain, reads.clone()), (&model, reads.clone())], &[], &new), both);
        // An edited source is compiled along, whether it reads the change or not.
        assert_eq!(only(&[(&plain, reads.clone()), (&model, calm.clone())], &[&model], &new), both);
        assert_eq!(only(&[(&plain, reads.clone()), (&model, reads.clone())], &[&model], &new), both);
        assert_eq!(only(&[(&plain, reads.clone()), (&graph, calm.clone())], &[&graph], &new), None);
        // A graph, an unlocated read on the platform row, unknown reads, a type that follows the change.
        assert_eq!(only(&[(&plain, reads.clone()), (&graph, reads.clone())], &[], &new), None);
        assert_eq!(only(&[(&plain, reads.clone()), (&platform, reads.clone())], &[], &new), None);
        assert_eq!(only(&[(&plain, reads.clone()), (&platform, None)], &[], &new), None);
        assert_eq!(only(&[(&inferred, reads.clone()), (&plain, calm.clone())], &[], &new), None);
        assert_eq!(only(&[(&plain, calm)], &[], &new), None);
        new.files.insert(plain.clone(), "changed meanwhile".into());
        assert_eq!(only(&[(&plain, reads)], &[], &new), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn graph_calls_are_not_plain_witnesses() {
        assert!(!plain_source("import dev.zacsweers.metro.createGraphFactory as factory\nval g by lazy { factory<G.Factory>() }"));
        assert!(!plain_source("import dev.zacsweers.metro.*\nfun graph() = createGraph<G>()"));
        assert!(plain_source("val g by lazy { ordinaryFactory() }"));
    }

    #[test]
    fn isolated_call_requires_one_exact_safe_call_rename() {
        let old = "return x?.lowercase() + y?.lowercase()";
        let new = old.replacen("lowercase", "toString", 1);
        let changes = Changes::from([("lowercase".into(), "toString".into())]);
        let hash = blake3::hash(old.as_bytes()).to_hex();
        let fits = |s: &str| safe_call(s, &hash[..32], &changes);
        assert!(fits(&new));
        assert!(!fits(&old.replace("lowercase", "toString")));
        assert!(!fits(&new.replace("?.", ".")));
        assert!(!fits(&new.replace("()", "(1)")));
        assert!(!fits(&format!("import example.f\n{new}")));
    }

    #[test]
    fn isolation_requires_the_last_compiled_classpath_and_same_deferred_source() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir_all(dir.join("ic")).unwrap();
        let mut old = Rec::default();
        old.files.insert("A.kt".into(), "a".into());
        old.files.insert("B.kt".into(), "b".into());
        old.saw.push(("api".into(), Ver { all: "v1".into(), snap: "same".into(), ..Default::default() }));
        let local = |r: &Rec, files: &[&str]| Local::read(&dir, r, &files.iter().map(|f| f.to_string()).collect::<Vec<_>>());
        assert!(local(&old, &["A.kt"]).is_none());
        let answer = Answer { msg: Msg::default().with("isolated-source", "A.kt"), notes: vec![] };
        assert!(Local::save(&dir, &old, &answer));
        assert_eq!(local(&old, &["A.kt"]).unwrap().single, Some(("A.kt".into(), "a".into())));
        assert!(local(&old, &["A.kt", "B.kt"]).unwrap().single.is_none());
        assert!(local(&old, &["B.kt"]).unwrap().single.is_none());
        old.saw[0].1.all = "v2".into();
        let skipped = local(&old, &["A.kt"]).unwrap();
        assert!(skipped.single.is_none());
        assert_eq!(skipped.deferred.as_deref(), Some("A.kt"));
        assert!(Local::save(&dir, &old, &Answer { msg: Msg::default(), notes: vec![] }));
        assert!(local(&old, &["B.kt"]).unwrap().deferred.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_replay_warnings_for_unchanged_inputs_without_fresh_diagnostics() {
        let request = Msg::default().with("root", "/src").with("modified", "/src/Body.kt")
            .all("source", ["/src/Body.kt", "/src/Entry.kt", "/src/Other.kt"]);
        let mut answer = Answer { msg: Msg::default().with("compiled", "/src/Body.kt"), notes: vec![
            Note { text: "file:///src/Other.kt:1:3 fresh".into(), error: false },
        ] };
        replay_warnings(&request, &mut answer, [
            "file:///src/Body.kt:1:1 fixed", "file:///src/Entry.kt:1:3 unchanged",
            "file:///src/Other.kt:1:3 stale", "file:///src/Missing.kt:1:1 missing", "global",
        ].map(String::from).into());
        assert_eq!(answer.notes.len(), 2);
        assert_eq!(answer.notes[1].text, "file:///src/Entry.kt:1:3 unchanged");
    }

    #[test]
    fn isolated_body_requires_one_matching_file_in_one_confirmed_round() {
        let request = ["Body.kt"];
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
    fn isolated_alias_requires_one_stable_target_and_the_exact_witness() {
        let alias = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert!(same_target_alias(&Changes::from([alias("a.Item", "a.Item as X")])));
        assert!(same_target_alias(&Changes::from([alias("a.Item as X", "a.Item as Y")])));
        assert!(!same_target_alias(&Changes::from([alias("a.Item", "b.Item as X")])));
        assert!(!same_target_alias(&Changes::from([alias("*a", "*b")])));
        assert!(!same_target_alias(&Changes::from([
            alias("a.Item", "a.Item as X"), alias("read", "load"),
        ])));
        let expected = ["Body.kt", "Witness.kt"];
        let round = Msg::default().with("rounds", "1").with("round-size", "2")
            .with("compiled", "Witness.kt");
        assert!(!only_modified(&expected, &round));
        assert!(!only_modified(&expected, &round.clone().with("compiled", "Other.kt")));
        assert!(only_modified(&expected, &round.with("compiled", "Body.kt")));
    }

    #[test]
    fn isolated_signature_replays_only_unaffected_source_warnings() {
        let request = Msg::default().with("root", "/src")
            .with("source", "/src/Entry.kt").with("source", "/src/Title.kt")
            .with("source", "/src/Reader.kt").with("modified", "/src/Title.kt");
        let answer = Msg::default().with("compiled", "/src/Title.kt").with("compiled", "/src/Reader.kt");
        let can_replay = |file| unaffected_warnings(&request, &answer, &[format!("file:///src/{file}.kt:1:2 warning")]);
        assert!(can_replay("Entry"));
        assert!(!can_replay("Title"));
        assert!(!can_replay("Reader"));
        assert!(!can_replay("Unknown"));
        assert!(!unaffected_warnings(&request, &answer, &["no location".into()]));
    }

    #[test]
    fn isolated_signatures_exclude_members_and_annotated_functions() {
        assert!(ordinary_functions("package demo\nprivate fun part(): String = \"ok\"\npublic fun message(i: Int = 0): String = part()\n"));
        assert!(!ordinary_functions("package demo\ninterface Provides { fun message(): String = \"ok\" }"));
        assert!(!ordinary_functions("package demo\n@Provides fun message(): String = \"ok\""));
        assert!(!ordinary_functions("package demo; interface Parent { fun read() = title() }\n"));
    }

    #[test]
    fn isolated_signature_needs_all_readers_and_complete_rounds() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir(&dir).unwrap();
        let file = |name| dir.join(name).to_str().unwrap().to_owned();
        let title = file("Title.kt");
        let reader = file("Reader.kt");
        fs::write(&title, "package demo\nfun title(x: Int = 0): String = \"hi\"").unwrap();
        fs::write(&reader, "package demo\nfun read(): String = title()").unwrap();
        let outside = Outside {
            every: HashSet::from([1]),
            witnesses: vec![file("Blank.kt")],
            dependency: None,
            local: Some(BTreeMap::from([
                (title.clone(), Some(vec![1])),
                (file("Blank.kt"), Some(vec![1])),
                (reader.clone(), Some(vec![u64::MAX, 1])),
            ])),
        };
        let blank = file("Blank.kt");
        let roots = [title.as_str(), blank.as_str()];
        let answer = Msg::default().with("round-size", "2").with("compiled", &title).with("compiled", &blank);
        let check = |a| plain_readers(&roots, &a, &outside, &HashSet::from([u64::MAX]));
        assert!(!check(answer.clone().with("rounds", "1")));
        let two = answer.with("rounds", "2").with("compiled", &reader);
        assert!(!check(two.clone()));
        let complete = two.with("round-size", "3");
        assert!(check(complete.clone()));
        fs::write(&reader, "package demo\ninterface Parent { fun read() = title() }").unwrap();
        assert!(!check(complete));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delegated_consumers_require_one_verified_package_transition() {
        let rec = |one: &str, two: &str| Rec {
            saw: vec![("one".into(), Ver { all: one.into(), ..Default::default() }),
                      ("two".into(), Ver { all: two.into(), ..Default::default() })], ..Default::default()
        };
        let edits = BTreeMap::from([("one".into(), ("a".into(), "b".into()))]);
        let old = rec("a", "x");
        assert!(package_transition(&old, &rec("b", "x"), &edits));
        assert!(!package_transition(&old, &rec("b", "x"), &BTreeMap::new()));
        assert!(!package_transition(&old, &rec("b", "y"), &edits));
        assert!(!package_transition(&old, &rec("c", "x"), &edits));
        assert!(!package_transition(&rec("c", "x"), &rec("b", "x"), &edits));
    }

    #[test]
    fn dependency_readers_require_complete_index_and_last_compiled_classpath() {
        let dir = std::env::temp_dir().join(crate::files::unique());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Read.kt").to_str().unwrap().to_string();
        let source = "package demo\nfun read(): String = dep.message()";
        fs::write(&path, source).unwrap();
        let mut rec = Rec::default();
        rec.files.insert(path.clone(), blake3::hash(source.as_bytes()).to_hex()[..32].to_owned());
        rec.frames.insert(path.clone(), shape::frame(source).unwrap());
        let names = HashSet::from([2]);
        let mut rows = BTreeMap::from([(path.clone(), Some(vec![1, 2]))]);
        let readers = package_readers(&rows, &rec, &names).unwrap();
        assert_eq!(readers, [path.clone()]);
        assert!(package_readers(&rows, &rec, &HashSet::from([3])).is_none());
        assert!(package_readers(&rows, &rec, &HashSet::from([2, 3])).is_none());
        rows.insert("Unknown.kt".into(), None);
        assert!(package_readers(&rows, &rec, &names).is_none());
        rows.remove("Unknown.kt");
        rec.frames.clear();
        assert!(package_readers(&rows, &rec, &names).is_none());
        let edit = Edit { files: vec![], outside: Some(Outside {
            every: HashSet::from([1]), local: None,
            dependency: Some(Dependency { classpath: "last".into(), readers, interfaces: HashSet::new() }), witnesses: vec!["Witness.kt".into()],
        }) };
        let mut state = Local { classpath: "last".into(), warnings: vec![], deferred: None, single: None };
        let request = Msg::default().with("libs-same", "false").with("modified", "Witness.kt");
        assert_eq!(isolation(&dir, &request, &edit, &state).unwrap(), ["Witness.kt", &path]);
        assert!(isolation(&dir, &request.clone().with("modified", "Other.kt"), &edit, &state).is_none());
        state.classpath = "stale".into();
        assert!(isolation(&dir, &request, &edit, &state).is_none());
        fs::remove_dir_all(dir).unwrap();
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
    fn isolated_star_requires_the_exact_original_explicit_import() {
        let old = "// header\npackage demo\nimport a.draw\n\nfun Sheet.show() { listen { draw() } }\n";
        let new = old.replace("import a.draw", "import a.*");
        let key = |t: &str| shape::metro_bodies(t.as_bytes()).unwrap();
        let (_, changes) = substitutions(&key(old), &key(&new)).unwrap();
        let digest = |t: &str| blake3::hash(t.as_bytes()).to_hex()[..32].to_string();
        assert!(explicit_to_star(&new, &digest(old), &changes));
        assert!(!explicit_to_star(old, &digest(&new), &changes));
        assert!(!explicit_to_star(&new.replace("listen", "open"), &digest(old), &changes));
        assert!(!explicit_to_star(&new.replace("a.*", "b.*"), &digest(old), &changes));
        for addition in ["import b.*\n", "@Deprecated(\"test\")\n"] {
            let prepend = |text: &str| text.replace("fun Sheet", &format!("{addition}fun Sheet"));
            assert!(!explicit_to_star(&prepend(&new), &digest(&prepend(old)), &changes));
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
