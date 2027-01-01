//! Reuse only complete KSP runs. A processor may read source text directly or
//! aggregate the whole module, regardless of the dependencies it reports.
use crate::{
    engine::{hash, Classes, Engine, Rec, Res, Ver},
    files::{err, remove},
    shape,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    fs, path::Path, sync::{Arc, Mutex},
};

// A name can be declared in any source, even in a typealias with no class
// file. Cache just the candidate names by source content, never a resolution
// or an inventory of paths. Each edit rebuilds the index for the live files.
#[derive(Default)]
pub struct DelegationIndex(Mutex<DeclaredTypes>);

#[derive(Default)]
struct DeclaredTypes {
    bytes: usize,
    by_digest: BTreeMap<String, Arc<[String]>>,
}

impl DeclaredTypes {
    const LIMIT: usize = 2 << 20;

    fn insert(&mut self, digest: &str, types: &Arc<[String]>) {
        let charge = 160 + digest.len() + types.iter().map(|name| 32 + name.len()).sum::<usize>();
        if charge > Self::LIMIT || self.by_digest.contains_key(digest) { return; }
        if self.bytes + charge > Self::LIMIT { *self = Self::default(); }
        self.bytes += charge;
        self.by_digest.insert(digest.to_owned(), types.clone());
    }
}

// Share one verified read between wrapper discovery, indexing and traversal.
// On a warm compile only generated sources and possible interfaces need text.
fn source<'a, 'b>(texts: &'a mut BTreeMap<&'b str, String>, file: &'b str, digest: &str) -> Res<Option<&'a str>> {
    match texts.entry(file) {
        Entry::Occupied(e) => Ok(Some(e.into_mut())),
        Entry::Vacant(e) => {
            let bytes = fs::read(file).map_err(err(Path::new(file)))?;
            if &blake3::hash(&bytes).to_hex()[..32] != digest { return Ok(None); }
            let Ok(text) = String::from_utf8(bytes) else { return Ok(None); };
            Ok(Some(e.insert(text)))
        }
    }
}

impl DelegationIndex {
    /// What an incremental compile has to include so that delegation comes
    /// out as in a clean build. Kotlin orders the delegated methods by the source of
    /// an interface, or by its class file when only the wrapper is compiled. So the
    /// wrappers go together with the sources of their interfaces and of everything
    /// these could inherit from. An interface of a dependency is a class file in a
    /// clean build, too, but its order may change without a change of its ABI.
    /// `Err` in it: the file that is not understood. Only a compile of the whole module is safe then.
    pub fn delegated_sources(&self, output: &Path, current: &Rec, modified: &[String]) -> Res<Result<Delegation, String>> {
        let unclear = |file: &str| Ok(Err(file.rsplit('/').next().unwrap().to_string()));
        let (mut found, mut names) = (Delegation::default(), BTreeSet::new());
        let mut texts = BTreeMap::new();
        // Metro can rebuild generated wrappers on any edit. A handwritten
        // wrapper explicitly being compiled needs its interface sources too.
        let changed: BTreeSet<_> = modified.iter().collect();
        for (name, digest) in &current.files {
            if !name.ends_with(".kt") || !(Path::new(name).starts_with(output) || changed.contains(name)) { continue; }
            let Some(text) = source(&mut texts, name, digest)? else { return unclear(name) };
            if !text.contains("by") { continue; }
            let Some(types) = shape::delegates(text) else { return unclear(name) };
            if !types.is_empty() { found.wrappers.insert(name.clone()); }
            names.extend(types);
        }
        if names.is_empty() { return Ok(Ok(found)); }
        let mut rows = Vec::with_capacity(current.files.len());
        for (file, digest) in &current.files {
            let cached = self.0.lock().unwrap().by_digest.get(digest).cloned();
            let types = if let Some(types) = cached { types } else {
                let Some(text) = source(&mut texts, file, digest)? else { return unclear(file) };
                let types: Arc<[String]> = shape::declared_types(text).into_iter().map(str::to_owned).collect();
                self.0.lock().unwrap().insert(digest, &types);
                types
            };
            rows.push((file, types));
        }
        let mut declared: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
        for (file, types) in &rows {
            for name in types.iter() { declared.entry(name).or_default().push(file); }
        }
        // Keep all declarations with the same simple name, regardless of package.
        let mut todo: Vec<String> = names.iter().cloned().collect();
        while let Some(name) = todo.pop() {
            for &file in declared.get(name.as_str()).into_iter().flatten() {
                let Some(text) = source(&mut texts, file, &current.files[file])? else { return unclear(file) };
                let Some((present, more)) = shape::header_names(text, &name) else { return unclear(file) };
                // The cheap substring index sees comments and literals. Only
                // drop false hits in straightforward Kotlin token streams.
                if !present && file.ends_with(".kt") && text.is_ascii() && !text.contains('\r')
                    && !text.contains("${") && !text.contains("\"\"\"") { continue; }
                // Kotlin reads Java from its source in every compile.
                if file.ends_with(".kt") && found.interfaces.insert(file.clone())
                    && !found.wrappers.contains(file) && text.contains("by") {
                    // Kotlin compiles the whole file. An interface source
                    // can also declare a wrapper for an unrelated interface.
                    let Some(types) = shape::delegates(text) else { return unclear(file) };
                    if !types.is_empty() { found.wrappers.insert(file.clone()); }
                    todo.extend(types.into_iter().filter(|n| names.insert(n.clone())));
                }
                todo.extend(more.into_iter().filter(|n| names.insert(n.to_string())).map(str::to_string));
            }
        }
        Ok(Ok(found))
    }
}

// A later round can recompile a handwritten wrapper that was not
// explicitly modified. Its interface closure was not included. KSP
// wrappers are already covered by the initial delegation scan.
pub fn late_delegation(at: &Path, answer: &crate::worker::Msg) -> bool {
    let generated = at.join("ksp");
    answer.list("implicit-source").any(|file| !Path::new(file).starts_with(&generated)
        && !fs::read_to_string(file).is_ok_and(|s| !s.contains("by")
            || shape::delegates(&s).is_some_and(|v| v.is_empty())))
}

#[derive(Default, Debug)]
pub struct Delegation {
    wrappers: BTreeSet<String>,
    /// What this module declares of their interfaces.
    interfaces: BTreeSet<String>,
}

impl Delegation {
    pub fn is_empty(&self) -> bool { self.wrappers.is_empty() }
    pub fn sources(&self, interfaces_only: bool) -> impl Iterator<Item = &String> {
        self.wrappers.difference(&self.interfaces).filter(move |_| !interfaces_only).chain(&self.interfaces)
    }
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct State {
    /// Only for processors known to depend on declarations. Rec.files always
    /// keeps the full inputs, including Java sources and Room schema files.
    declarations: Option<BTreeMap<String, String>>,
    /// Narrower than known processors. Never use these for dependency
    /// reachability or for the shared declaration action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<BTreeMap<String, String>>,
    /// Independent of source reuse. A processor may read source text but
    /// see dependencies only as binary declarations through the resolver.
    #[serde(default)]
    binary_declarations: bool,
    output: String,
    previous: Option<Previous>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Previous {
    inputs: String,
    output: String,
    #[serde(default)]
    known: bool,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    binary_declarations: bool,
}

// A nonempty override replaces automatic detection. It must cover the
// actual ServiceLoader result, including transitive providers.
pub fn binary_declarations(declared: &BTreeSet<String>, providers: &[&str], detected: bool) -> bool {
    if providers.is_empty() || providers.contains(&"") { return false; }
    if declared.is_empty() { return detected; }
    providers.iter().all(|p| declared.contains(*p))
}

pub fn known(providers: &[&str]) -> bool {
    !providers.is_empty()
        && providers.iter().all(|p| {
            matches!(
                *p,
                "androidx.room.RoomKspProcessor$Provider"
                    | "dagger.internal.codegen.KspComponentProcessor$Provider"
                    | "dagger.hilt.processor.internal.root.KspRootProcessor$Provider"
            )
        })
}

// Hilt 2.59 registers several providers together. Only allow the reviewed
// set with both pinned compiler jars and the full dependency key. This does
// not opt Hilt into the weaker warm classpath-reachability shortcut.
const HILT_PROVIDERS: &[&str] = &[
    "dagger.hilt.android.processor.internal.androidentrypoint.KspAndroidEntryPointProcessor$Provider",
    "dagger.hilt.android.processor.internal.bindvalue.KspBindValueProcessor$Provider",
    "dagger.hilt.android.processor.internal.customtestapplication.KspCustomTestApplicationProcessor$Provider",
    "dagger.hilt.android.processor.internal.viewmodel.KspViewModelProcessor$Provider",
    "dagger.hilt.processor.internal.aggregateddeps.KspAggregatedDepsProcessor$Provider",
    "dagger.hilt.processor.internal.aliasof.KspAliasOfProcessor$Provider",
    "dagger.hilt.processor.internal.definecomponent.KspDefineComponentProcessor$Provider",
    "dagger.hilt.processor.internal.earlyentrypoint.KspEarlyEntryPointProcessor$Provider",
    "dagger.hilt.processor.internal.generatesrootinput.KspGeneratesRootInputProcessor$Provider",
    "dagger.hilt.processor.internal.originatingelement.KspOriginatingElementProcessor$Provider",
    "dagger.hilt.processor.internal.root.KspComponentTreeDepsProcessor$Provider",
    "dagger.hilt.processor.internal.root.KspRootProcessor$Provider",
    "dagger.hilt.processor.internal.uninstallmodules.KspUninstallModulesProcessor$Provider",
    "dagger.internal.codegen.KspComponentProcessor$Provider",
];

pub fn hilt_declarations(providers: &[&str], hilt: &str, dagger: &str) -> bool {
    hilt == "f706cb7645564df66e5a0fbf772efb38861dc813c252eafebf556d8ff2405aab"
        && dagger == "6a0a2ec75e775ff8cdcd84c8b0bfa975730bf000c24d6178f1662a27b94a098e"
        && providers.len() == HILT_PROVIDERS.len()
        && HILT_PROVIDERS.iter().all(|p| providers.contains(p))
}

pub fn declarations(r: &Rec, old: Option<&Rec>) -> Res<BTreeMap<String, String>> {
    source_hashes(r, old, false, Pass::Compare)
}

enum Pass { Compare, Finish }

fn source_hashes(r: &Rec, old: Option<&Rec>, local: bool, pass: Pass) -> Res<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for (file, digest) in &r.files {
        let cached = old
            .filter(|o| o.files.get(file) == Some(digest))
            .and_then(|o| {
                let state = o.ksp.as_ref()?;
                (if local { &state.local } else { &state.declarations }).as_ref()?.get(file)
            });
        // After processing, still verify every Kotlin input against its
        // pre-run digest. Only the declaration scan can be reused.
        let bytes = if file.ends_with(".kt") && (cached.is_none() || matches!(pass, Pass::Finish)) {
            let bytes = fs::read(file).map_err(err(Path::new(file)))?;
            if &blake3::hash(&bytes).to_hex()[..32] != digest {
                return Err(format!("{file} changed while checking KSP inputs"));
            }
            Some(bytes)
        } else { None };
        let value = if let Some(h) = cached {
            h.clone()
        } else if let Some(bytes) = bytes {
            let shape = if local { shape::local_ksp(&bytes) } else { shape::kotlin(&bytes) };
            shape.to_hex().to_string()
        } else {
            digest.clone()
        };
        result.insert(file.clone(), value);
    }
    Ok(result)
}

fn inputs(r: &Rec) -> String {
    // A downstream processor can read dependency bodies, even when Kotlin
    // sees no API change. Only restore the exact ordered class path.
    hash(["ksp-undo-v2", &r.key].into_iter()
        .chain(r.files.iter().flat_map(|(path, content)| [path.as_str(), content.as_str()]))
        .chain(["dependencies"])
        .chain(r.saw.iter().flat_map(|(id, v)| [
            id.as_str(), v.all.as_str(), v.snap.as_str(), v.classes.as_str(),
        ])))
}

impl Engine {
    // Include generated Java, Kotlin, classes, resources and any exported schemas.
    fn ksp_output(&self, at: &Path, dirs: &[&str]) -> Res<Option<String>> {
        let mut hashes = Vec::new();
        for name in dirs {
            let dir = at.join(name);
            if !dir.is_dir() {
                return Ok(None);
            }
            for (path, h) in self.hashes.tree(&dir)? {
                hashes.push(format!("{name}/{path}"));
                hashes.push(h.to_hex().to_string());
            }
        }
        Ok(Some(hash(hashes)))
    }

    pub fn ksp_intact(&self, at: &Path, dirs: &[&str], old: &Rec) -> Res<bool> {
        Ok(
            old.ksp.as_ref().map(|s| &s.output) == self.ksp_output(at, dirs)?.as_ref()
                && old.ksp.is_some(),
        )
    }

    /// After forget() has marked this step busy, keep at most one earlier
    /// result beside the live one. Neither is trusted after an interrupted swap.
    /// The caller checks tool, processor and option keys and the live outputs.
    /// The saved record also authenticates the old dependency versions.
    pub fn rotate_ksp(
        &self,
        at: &Path,
        dirs: &[&str],
        old: Option<&Rec>,
        r: &mut Rec,
    ) -> Res<bool> {
        let previous = at.join("ksp-previous");
        let saving = at.join("ksp-saving");
        remove(&saving)?;
        let cached = old.and_then(|o| o.ksp.as_ref()?.previous.as_ref());
        let restore = match cached {
            Some(p) if p.inputs == inputs(r) => {
                self.ksp_output(&previous, dirs)?.as_ref() == Some(&p.output)
            }
            _ => false,
        };
        if let Some(o) = old {
            fs::create_dir_all(&saving).map_err(err(&saving))?;
            r.ksp.get_or_insert_with(State::default).previous = Some(Previous {
                inputs: inputs(o),
                output: o.ksp.as_ref().unwrap().output.clone(),
                known: o.ksp.as_ref().unwrap().known(),
                local: o.ksp.as_ref().unwrap().local.is_some(),
                binary_declarations: o.ksp.as_ref().unwrap().binary_declarations,
            });
            if restore {
                r.ksp.as_mut().unwrap().binary_declarations = cached.unwrap().binary_declarations;
            }
        }
        for name in dirs {
            let live = at.join(name);
            if old.is_some() {
                fs::rename(&live, saving.join(name)).map_err(err(&live))?;
            } else {
                remove(&live)?;
            }
            if restore {
                fs::rename(previous.join(name), &live).map_err(err(&live))?;
            }
        }
        remove(&previous)?;
        if old.is_some() {
            fs::rename(&saving, &previous).map_err(err(&previous))?;
        }
        Ok(restore)
    }

    pub fn finish_ksp(&self, at: &Path, dirs: &[&str], r: &mut Rec, old: Option<&Rec>, known: bool, local: bool) -> Res {
        let mut state = r.ksp.take().unwrap_or_default();
        state.output = self.ksp_output(at, dirs)?.ok_or("KSP output is missing")?;
        state.declarations = if known {
            Some(source_hashes(r, old, false, Pass::Finish)?)
        } else {
            None
        };
        if local && !known { state.local = Some(source_hashes(r, old, true, Pass::Finish)?); }
        r.ksp = Some(state);
        Ok(())
    }
}

// The full index includes string literals and class references from code.
// Declaration-only providers can ignore those mentions.
fn same_declarations(before: &Classes, after: &Classes) -> bool {
    before.len() == after.len() && before.iter().all(|(name, a)| {
        after.get(name).is_some_and(|b| {
            // EnclosingMethod classes have no public shape. An identical
            // row is as safe as an identical index, but a changed opaque
            // row cannot prove that only the method body changed.
            !a.shape.is_empty() && a.shape == b.shape
                && a.declared == b.declared && a.supers == b.supers
                && (a.shape != "-" || a.mentioned == b.mentioned)
        })
    })
}

impl Engine {
    pub fn same_ksp_classes(&self, a: &Ver, b: &Ver) -> bool {
        match (self.classes(a), self.classes(b)) {
            (Ok(before), Ok(after)) => same_declarations(&before, &after),
            _ => false,
        }
    }
}

impl State {
    pub fn trust_binary_declarations(&mut self) {
        self.binary_declarations = true;
    }

    pub fn unchanged_binaries(
        &self, old: &Rec, new: &Rec, same_classes: impl Fn(&Ver, &Ver) -> bool,
    ) -> bool {
        self.binary_declarations && old.files == new.files && old.saw.len() == new.saw.len()
            && old.saw.iter().zip(&new.saw).all(|((a, x), (b, y))| {
                a == b && (x == y || (a.ends_with(" kotlin")
                    && !x.snap.is_empty() && x.snap == y.snap
                    && !x.classes.is_empty() && !y.classes.is_empty()
                    && (x.classes == y.classes || same_classes(x, y))))
            })
    }

    pub fn known(&self) -> bool {
        self.declarations.is_some()
    }

    pub fn same_sources(&self, old: &Rec, r: &Rec) -> Res<bool> {
        if old.files == r.files {
            return Ok(true);
        }
        if let Some(before) = &self.local {
            return Ok(old.saw == r.saw && *before == source_hashes(r, Some(old), true, Pass::Compare)?);
        }
        match &self.declarations {
            Some(before) => Ok(*before == declarations(r, Some(old))?),
            None => Ok(false),
        }
    }

    pub fn previous_sources(&self) -> (bool, bool) {
        self.previous.as_ref().map_or((false, false), |p| (p.known, p.local))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_wrappers_are_compiled_with_the_sources_of_their_interfaces() {
        use crate::files;
        let root = std::env::temp_dir().join(files::unique());
        let output = root.join("ksp");
        let mut inputs = Rec::default();
        let put = |inputs: &mut Rec, name: &str, text: &str| {
            let file = root.join(name);
            files::write(&file, text.as_bytes()).unwrap();
            inputs.files.insert(crate::engine::s(&file), blake3::hash(text.as_bytes()).to_hex()[..32].to_string());
        };
        let index = DelegationIndex::default();
        let of = |inputs: &Rec| index.delegated_sources(&output, inputs, &[]).unwrap().map(|files| {
            assert!(files.sources(true).all(|f| f.contains("/src/")));
            files.sources(false).map(|f| f.strip_prefix(&crate::engine::s(&root)).unwrap()[1..].to_string()).collect::<Vec<_>>()
        });
        put(&mut inputs, "src/User.kt", "class User(x: Api) : Api by x");
        put(&mut inputs, "ksp/java/By.java", "class By {}");
        put(&mut inputs, "ksp/kotlin/Nearby.kt", "class Nearby(val bytes: Int)");
        // An unrelated edit does not force the handwritten wrapper.
        assert_eq!(of(&inputs).unwrap(), [""; 0]);
        let mut direct = inputs.clone();
        put(&mut direct, "src/Api.kt", "interface Api : Parent");
        put(&mut direct, "src/Parent.kt", "interface Parent");
        let changed = [crate::engine::s(&root.join("src/User.kt"))];
        let roots = index.delegated_sources(&output, &direct, &changed).unwrap().unwrap();
        assert_eq!(roots.sources(true).map(|s| s.rsplit('/').next().unwrap()).collect::<Vec<_>>(), ["Api.kt", "Parent.kt"]);
        put(&mut direct, "src/Api.kt", "interface Api : Parent\nclass Second(x: Other) : Other by x");
        put(&mut direct, "src/Other.kt", "interface Other");
        let roots = index.delegated_sources(&output, &direct, &changed).unwrap().unwrap();
        assert_eq!(roots.sources(true).map(|s| s.rsplit('/').next().unwrap()).collect::<Vec<_>>(),
            ["Api.kt", "Other.kt", "Parent.kt"]);
        // An interface of a dependency.
        put(&mut inputs, "ksp/kotlin/Wrapper.kt", "class Wrapper(x: Api) : Api\nby/* delegate */ x");
        let comment = "/** interface Api */\nclass Doc { val message = \"typealias Api\" }";
        put(&mut inputs, "src/Doc.kt", comment);
        assert_eq!(of(&inputs).unwrap(), ["ksp/kotlin/Wrapper.kt"]);
        // Warm declarations are keyed by content. New, moved, changed and
        // removed sources must affect the result, even under the same name.
        let mut moved = inputs.clone();
        let doc = crate::engine::s(&root.join("src/Doc.kt"));
        put(&mut moved, "src/Doc.kt", "package x\ninterface /* note */ `Api`");
        assert_eq!(of(&moved).unwrap(), ["ksp/kotlin/Wrapper.kt", "src/Doc.kt"]);
        put(&mut moved, "src/Another.kt", "package y\ninterface Api");
        assert_eq!(of(&moved).unwrap(), ["ksp/kotlin/Wrapper.kt", "src/Another.kt", "src/Doc.kt"]);
        moved.files.remove(&doc);
        put(&mut moved, "src/Moved.kt", "package x\ninterface /* note */ `Api`");
        assert_eq!(of(&moved).unwrap(), ["ksp/kotlin/Wrapper.kt", "src/Another.kt", "src/Moved.kt"]);
        put(&mut inputs, "src/Doc.kt", comment);
        assert_eq!(of(&inputs).unwrap(), ["ksp/kotlin/Wrapper.kt"]);
        // Keep the conservative candidate for ambiguous string templates,
        // unusual line endings and non-ASCII input.
        let mut uncertain = inputs.clone();
        for text in [
            r#"class Odd { val t = "interface Api ${1}" }"#,
            r#"class Odd { val t = """interface Api""" }"#,
            "// header\rinterface Api",
            "\u{feff}interface Api",
        ] {
            put(&mut uncertain, "src/Odd.kt", text);
            assert_eq!(of(&uncertain).unwrap(), ["ksp/kotlin/Wrapper.kt", "src/Odd.kt"]);
        }
        // Its own ones, through Java, an alias and another spelling.
        put(&mut inputs, "src/Api.kt", "import a.Base as Parent\ninterface Api : Parent { val other: Other }");
        put(&mut inputs, "src/Base.kt", "interface Base : Old");
        put(&mut inputs, "src/Old.java", "interface Old extends Root {}");
        put(&mut inputs, "src/Root.kt", "typealias Root = Real");
        put(&mut inputs, "src/Real.kt", "interface Real");
        put(&mut inputs, "src/Other.kt", "interface Other");
        assert_eq!(of(&inputs).unwrap(), ["ksp/kotlin/Wrapper.kt", "src/Api.kt", "src/Base.kt", "src/Real.kt", "src/Root.kt"]);
        // A cached name still needs a verified header at the current path.
        files::write(&root.join("src/Base.kt"), b"interface Base : New").unwrap();
        assert_eq!(of(&inputs).unwrap_err(), "Base.kt");
        put(&mut inputs, "src/Base.kt", "interface Base : Old");
        // The generated file may itself declare the delegated interface.
        let mut combined = inputs.clone();
        put(&mut combined, "ksp/kotlin/Wrapper.kt", "interface Local\nclass Wrapper(x: Local) : Local by x");
        let combined = index.delegated_sources(&output, &combined, &[]).unwrap().unwrap();
        assert_eq!(combined.sources(true).count(), 1);
        assert_eq!(combined.sources(false).count(), 1);
        // Not understood, or changed since it was hashed.
        let good = inputs.clone();
        put(&mut inputs, "ksp/kotlin/Wrapper.kt", "class Wrapper(x: Api<Int>) : Api<Int> by x");
        assert_eq!(of(&inputs).unwrap_err(), "Wrapper.kt");
        assert_eq!(of(&good).unwrap_err(), "Wrapper.kt");
        files::remove(&root).unwrap();
    }

    #[test]
    fn delegation_index_bounds_memory_and_does_not_charge_a_hit_twice() {
        let mut cache = DeclaredTypes::default();
        let names: Arc<[String]> = Arc::new(["Api".to_string()]);
        cache.insert("first", &names);
        let charge = cache.bytes;
        cache.insert("first", &names);
        assert_eq!(cache.bytes, charge);
        cache.bytes = DeclaredTypes::LIMIT;
        cache.insert("other", &names);
        assert_eq!(cache.bytes, charge);
        assert!(!cache.by_digest.contains_key("first"));
        assert_eq!(cache.by_digest["other"], names);
        cache.insert("huge", &Arc::from(["x".repeat(DeclaredTypes::LIMIT)]));
        assert!(!cache.by_digest.contains_key("huge"));
        assert_eq!(cache.bytes, charge);
    }

    #[test]
    fn hilt_requires_both_pins_and_all_reviewed_providers() {
        let hilt = "f706cb7645564df66e5a0fbf772efb38861dc813c252eafebf556d8ff2405aab";
        let dagger = "6a0a2ec75e775ff8cdcd84c8b0bfa975730bf000c24d6178f1662a27b94a098e";
        assert!(hilt_declarations(HILT_PROVIDERS, hilt, dagger));
        assert!(!hilt_declarations(HILT_PROVIDERS, "", dagger));
        assert!(!hilt_declarations(HILT_PROVIDERS, hilt, ""));
        let mut changed = HILT_PROVIDERS.to_vec();
        changed[0] = "custom.BodyReader";
        assert!(!hilt_declarations(&changed, hilt, dagger));
        assert!(!known(HILT_PROVIDERS));
    }

    #[test]
    fn automatic_detection_requires_evidence_and_respects_overrides() {
        let default = BTreeSet::new();
        assert!(binary_declarations(&default, &["example.Provider"], true));
        assert!(!binary_declarations(&default, &["example.Provider"], false));
        assert!(!binary_declarations(&default, &[], true));
        assert!(!binary_declarations(&default, &[""], true));
        let declared = BTreeSet::from(["example.Provider".into()]);
        assert!(!binary_declarations(&declared, &["example.Provider", "transitive.Reader"], true));
    }

    #[test]
    fn binary_declarations_require_every_loaded_provider() {
        let declared = BTreeSet::from(["example.Provider".into(), "other.Outer$Provider".into()]);
        assert!(binary_declarations(&declared, &["example.Provider"], false));
        assert!(binary_declarations(&declared, &["other.Outer$Provider", "example.Provider"], false));
        assert!(!binary_declarations(&declared, &[], false));
        assert!(!binary_declarations(&BTreeSet::new(), &["example.Provider"], false));
        assert!(!binary_declarations(&declared, &["example.Provider", "transitive.Reader"], false));
        assert!(!binary_declarations(&declared, &["other.Outer.Provider"], false));
        assert!(!binary_declarations(&declared, &["example.ProviderExtra"], false));
    }

    #[test]
    fn declaration_comparison_only_ignores_body_mentions() {
        use crate::engine::Class;
        let class = Class {
            shape: "members".into(), declared: vec!["api/Type".into()],
            supers: vec!["api/Base".into()], mentioned: vec!["old".into()],
        };
        let before = Classes::from([("api/Owner".into(), class)]);
        let mut after = before.clone();
        after.get_mut("api/Owner").unwrap().mentioned = vec!["new".into()];
        assert!(same_declarations(&before, &after));
        for modify in [
            (|c: &mut Class| c.shape.push('x')) as fn(&mut Class),
            |c| c.declared.clear(),
            |c| c.supers.clear(),
        ] {
            let mut changed = after.clone();
            modify(changed.get_mut("api/Owner").unwrap());
            assert!(!same_declarations(&before, &changed));
        }
        let mut local = before["api/Owner"].clone();
        local.shape = "-".into();
        let mut mixed = before.clone();
        mixed.insert("api/Owner$1".into(), local.clone());
        let mut edited = after.clone();
        edited.insert("api/Owner$1".into(), local);
        assert!(same_declarations(&mixed, &edited));
        edited.get_mut("api/Owner$1").unwrap().mentioned.clear();
        assert!(!same_declarations(&mixed, &edited));
        assert!(!same_declarations(&mixed, &after));
        let mut unknown = before.clone();
        unknown.get_mut("api/Owner").unwrap().shape.clear();
        assert!(!same_declarations(&unknown, &unknown));
        let renamed = Classes::from([("api/Other".into(), before["api/Owner"].clone())]);
        assert!(!same_declarations(&before, &renamed));
        assert!(!same_declarations(&before, &Classes::new()));
    }

    #[test]
    fn binary_reuse_requires_unchanged_order_and_both_declaration_views() {
        use crate::engine::Ver;
        let version = Ver { all: "body".into(), snap: "members".into(), classes: "types".into() };
        let mut old = Rec::default();
        old.saw = vec![("a kotlin".into(), version.clone()), ("b kotlin".into(), version)];
        let mut new = old.clone();
        new.saw[0].1.all = "new body".into();
        let mut state = State::default();
        assert!(!state.unchanged_binaries(&old, &new, |_, _| false));
        state.trust_binary_declarations();
        assert!(state.unchanged_binaries(&old, &new, |_, _| false));
        assert!(!state.known());
        for mutate in [
            (|r: &mut Rec| r.saw.reverse()) as fn(&mut Rec),
            |r| { r.saw.pop(); },
            |r| r.saw[0].1.snap.push('x'),
            |r| r.saw[0].1.classes.push('x'),
            |r| { r.files.insert("User.kt".into(), "changed".into()); },
        ] {
            let mut changed = new.clone();
            mutate(&mut changed);
            assert!(!state.unchanged_binaries(&old, &changed, |_, _| false));
        }
        old.saw[0].1.classes.clear();
        new.saw[0].1.classes.clear();
        assert!(!state.unchanged_binaries(&old, &new, |_, _| false));
    }

    #[test]
    fn every_provider_must_be_known() {
        let room = "androidx.room.RoomKspProcessor$Provider";
        assert!(known(&[room]));
        // Keep full input invalidation for Room 3 until its declaration
        // and classpath shortcuts have their own parity coverage.
        assert!(!known(&["androidx.room3.RoomProcessor$Provider"]));
        assert!(!known(&[]));
        assert!(!known(&[room, "custom.SourceReader"]));
        assert!(!known(&["androidx.room.NotRoom"]));
    }

    #[test]
    fn undo_requires_the_exact_ordered_dependency_contents() {
        use crate::engine::Ver;
        let mut r = Rec::default();
        r.saw.push(("a".into(), Ver { all: "first".into(), ..Ver::default() }));
        r.saw.push(("b".into(), Ver { all: "second".into(), ..Ver::default() }));
        let original = inputs(&r);
        r.saw.reverse();
        assert_ne!(original, inputs(&r));
        r.saw.reverse();
        r.saw[0].1.all = "changed body".into();
        assert_ne!(original, inputs(&r));
        r.saw[0].1.all = "first".into();
        assert_eq!(original, inputs(&r));
        r.key.push_str("different processor");
        assert_ne!(original, inputs(&r));
    }

    #[test]
    fn finishing_rechecks_bytes_and_keeps_source_views_separate() {
        let file = std::env::temp_dir().join(format!("{}.kt", crate::files::unique()));
        let path = crate::engine::s(&file);
        let record = |text: &str| {
            fs::write(&file, text).unwrap();
            let digest = blake3::hash(text.as_bytes()).to_hex()[..32].to_string();
            Rec { files: [(path.clone(), digest)].into(), ..Default::default() }
        };
        let mut old = record("fun f() { println(1) }");
        let local = source_hashes(&old, None, true, Pass::Finish).unwrap();
        let known = declarations(&old, None).unwrap();
        assert_ne!(local, known);
        old.ksp = Some(State { local: Some(local.clone()), ..Default::default() });
        assert_eq!(source_hashes(&old, Some(&old), true, Pass::Finish).unwrap(), local);
        assert_eq!(source_hashes(&old, Some(&old), false, Pass::Finish).unwrap(), known);
        let new = record("fun changed() { println(2) }");
        assert!(source_hashes(&old, Some(&old), true, Pass::Finish).is_err());
        let changed = source_hashes(&new, Some(&old), true, Pass::Finish).unwrap();
        assert_ne!(changed, local);
        assert_eq!(changed, source_hashes(&new, None, true, Pass::Finish).unwrap());
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn unrecognized_processors_observe_even_block_edits() {
        let old = Rec {
            files: [("F.kt".into(), "old".into())].into(),
            ..Default::default()
        };
        let mut new = old.clone();
        new.files.insert("F.kt".into(), "new".into());
        assert!(!State::default().same_sources(&old, &new).unwrap());
        assert_ne!(inputs(&old), inputs(&new));
        new.files = [("G.kt".into(), "old".into())].into();
        assert_ne!(inputs(&old), inputs(&new));
    }
}
