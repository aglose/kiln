//! Reuse only complete KSP runs. A processor may read source text directly or
//! aggregate the whole module, regardless of the dependencies it reports.
use crate::{
    engine::{hash, Engine, Rec, Res},
    files::{err, remove},
    shape,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};

/// A delegation to a class-path interface always sees a binary declaration.
/// A local one can see source on a clean build and a class file on an edit.
/// Do not infer ownership from a short name or stale cached class descriptions.
pub fn may_delegate(output: &Path, old: &Rec, current: &Rec, classpath: &[PathBuf]) -> Res<bool> {
    let mut targets = std::collections::BTreeSet::new();
    for (name, digest) in &current.files {
        let file = Path::new(name);
        if !file.starts_with(output) || !name.ends_with(".kt") { continue; }
        let text = fs::read_to_string(file).map_err(err(file))?;
        if &blake3::hash(text.as_bytes()).to_hex()[..32] != digest { return Ok(true); }
        if !text.contains("by") { continue; }
        let Some(types) = shape::delegated_types(&text) else { return Ok(true) };
        if !types.is_empty() && old.files.get(name) != Some(digest) { return Ok(true); }
        targets.extend(types);
    }
    if targets.is_empty() { return Ok(false); }
    if old.saw != current.saw || !old.files.keys().eq(current.files.keys()) { return Ok(true); }
    let dirs: Vec<_> = classpath.iter().filter(|d| d.is_dir()).collect();
    for target in &targets {
        let mut found = false;
        for dir in &dirs {
            let file = dir.join(format!("{target}.class"));
            let bytes = match fs::read(&file) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Ok(true),
            };
            if found || !shape::refs(&bytes).is_ok_and(|r| r.name == *target && r.access & 0x0200 != 0) {
                return Ok(true);
            }
            found = true;
        }
        if !found { return Ok(true); }
    }
    for (file, digest) in &current.files {
        let Ok(text) = fs::read_to_string(file) else { return Ok(true) };
        if &blake3::hash(text.as_bytes()).to_hex()[..32] != digest
            || targets.iter().any(|path| shape::declares_type(&text, path.rsplit('/').next().unwrap())) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct State {
    /// Only for processors known to depend on declarations. Rec.files always
    /// keeps the full inputs, including Java sources and Room schema files.
    declarations: Option<BTreeMap<String, String>>,
    output: String,
    previous: Option<Previous>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Previous {
    inputs: String,
    output: String,
    #[serde(default)]
    known: bool,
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
    let mut result = BTreeMap::new();
    for (file, digest) in &r.files {
        let cached = old
            .filter(|o| o.files.get(file) == Some(digest))
            .and_then(|o| o.ksp.as_ref()?.declarations.as_ref()?.get(file));
        let value = if let Some(h) = cached {
            h.clone()
        } else if file.ends_with(".kt") {
            let bytes = fs::read(file).map_err(err(Path::new(file)))?;
            if &blake3::hash(&bytes).to_hex()[..32] != digest {
                return Err(format!("{file} changed while checking KSP inputs"));
            }
            shape::kotlin(&bytes).to_hex().to_string()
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
            });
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

    pub fn finish_ksp(&self, at: &Path, dirs: &[&str], r: &mut Rec, known: bool) -> Res {
        let mut state = r.ksp.take().unwrap_or_default();
        state.output = self.ksp_output(at, dirs)?.ok_or("KSP output is missing")?;
        state.declarations = if known {
            Some(declarations(r, None)?)
        } else {
            None
        };
        r.ksp = Some(state);
        Ok(())
    }
}

impl State {
    pub fn known(&self) -> bool {
        self.declarations.is_some()
    }

    pub fn same_sources(&self, old: &Rec, r: &Rec) -> Res<bool> {
        if old.files == r.files {
            return Ok(true);
        }
        match &self.declarations {
            Some(before) => Ok(*before == declarations(r, Some(old))?),
            None => Ok(false),
        }
    }

    pub fn previous_known(&self) -> bool {
        self.previous.as_ref().is_some_and(|p| p.known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_generated_kotlin_can_trigger_the_delegation_fallback() {
        use crate::files;
        let root = std::env::temp_dir().join(files::unique());
        let output = root.join("ksp");
        let generated = output.join("kotlin/Wrapper.kt");
        let mut inputs = Rec::default();
        for file in [root.join("src/User.kt"), output.join("java/By.java"), generated.clone()] {
            inputs.files.insert(crate::engine::s(&file), String::new());
        }
        let initial = b"class Nearby(val bytes: Int)";
        files::write(&generated, initial).unwrap();
        inputs.files.insert(crate::engine::s(&generated), blake3::hash(initial).to_hex()[..32].to_string());
        assert!(!may_delegate(&output, &inputs, &inputs, &[]).unwrap());
        files::write(&generated, b"class Changed").unwrap();
        assert!(may_delegate(&output, &inputs, &inputs, &[]).unwrap());
        let local = b"class Wrapper(x: Api) : Api\nby/* delegate */ x";
        files::write(&generated, local).unwrap();
        inputs.files.insert(crate::engine::s(&generated), blake3::hash(local).to_hex()[..32].to_string());
        assert!(may_delegate(&output, &inputs, &inputs, &[]).unwrap());
        files::remove(&root).unwrap();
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
