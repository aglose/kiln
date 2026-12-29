//! Generate source and runtime trees together. A stamp covers both the
//! source directory and every output so removal and corruption are visible.
use crate::{
    compose_resources,
    engine::{hash, Res},
    files,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tandoor_xdl::project::{ComposeResources, Module};

pub fn sources(at: &Path, common: bool) -> PathBuf {
    at.join("compose-generated")
        .join(if common { "common" } else { "actual" })
}

fn fingerprint(dir: &Path, hashes: &files::Hashes) -> Res<String> {
    let mut parts = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(folder) = pending.pop() {
        for name in compose_resources::children(&folder)? {
            let file = folder.join(name);
            parts.push(files::below(&file, dir));
            if file.is_dir() {
                parts.push("dir".into());
                pending.push(file);
            } else {
                parts.push(hashes.of(&file)?.to_hex().to_string());
            }
        }
    }
    Ok(hash(parts))
}

// Missing conventional inputs are fine. Never look through a symlink, even
// when checking for a second tree in a platform source set.
fn directory(path: &Path) -> Res<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => Err(format!(
            "unsupported Compose resource symlink {}",
            path.display()
        )),
        Ok(meta) => Ok(meta.is_dir()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(files::err(path)(e)),
    }
}

fn source(root: &Path, m: &Module, custom: Option<&str>) -> Res<PathBuf> {
    let kmp = m.kotlin.kmp.is_some();
    let relative = if let Some(path) = custom {
        if !kmp || !ComposeResources::valid_source_directory(path) {
            return Err(format!(
                "{}: invalid Compose resource sourceDirectory",
                m.path
            ));
        }
        path
    } else if kmp {
        "src/commonMain/composeResources"
    } else {
        "src/main/composeResources"
    };
    let module = root.join(&m.dir);
    let mut src = root.to_owned();
    for part in Path::new(&m.dir).join(relative).components() {
        src.push(part);
        if !directory(&src)? {
            return Err(format!(
                "{}: missing Compose resources at {}",
                m.path,
                module.join(relative).display()
            ));
        }
    }
    let base = module.join("src");
    if directory(&base)? {
        for entry in fs::read_dir(&base).map_err(files::err(&base))? {
            let set = entry.map_err(files::err(&base))?.path();
            if !directory(&set)? {
                continue;
            }
            let dir = set.join("composeResources");
            if (custom.is_some() || dir != src) && directory(&dir)? {
                return Err(format!(
                    "{}: unsupported Compose resource directory {}",
                    m.path,
                    dir.display()
                ));
            }
        }
    }
    Ok(src)
}

pub fn prepare(root: &Path, m: &Module, at: &Path, hashes: &files::Hashes) -> Res<bool> {
    let Some(opts) = &m.features.compose_resources else {
        return Ok(false);
    };
    let kmp = m.kotlin.kmp.is_some();
    let src = source(root, m, opts.source_directory.as_deref())?;
    let out = at.join("compose-generated");
    // TANDOOR_OUT may redirect the output tree into the module.
    if out.starts_with(&src) || src.starts_with(&out) {
        return Err(format!(
            "{}: Compose resources overlap generated outputs",
            m.path
        ));
    }
    let stamp = at.join("compose-generated.inputs");
    let inputs = fingerprint(&src, hashes)?;
    // Native stamps can survive an upgrade of the Tandoor executable.
    let key = hash([
        include_str!("compose_resources.rs"),
        &format!("{kmp} {opts:?}"),
        &inputs,
    ]);
    if let Ok(old) = fs::read_to_string(&stamp) {
        // A changed input already requires regeneration. Only traverse and
        // verify the output tree when it is a candidate for reuse.
        if let Some((previous, output)) = old.split_once(' ') {
            if previous == key && directory(&out)? && output == fingerprint(&out, hashes)? {
                return Ok(false);
            }
        }
    }
    files::remove(&stamp)?;
    files::remove(&out)?;
    fs::create_dir_all(&out).map_err(files::err(&out))?;
    compose_resources::generate(
        &src,
        &out,
        &opts.package,
        &opts.class_name,
        opts.public,
        kmp,
    )
    .map_err(|e| format!("{}: {e}", m.path))?;
    if source(root, m, opts.source_directory.as_deref())? != src
        || fingerprint(&src, hashes)? != inputs
    {
        return Err(format!(
            "{}: Compose resources changed during generation, build again",
            m.path
        ));
    }
    files::write(
        &stamp,
        format!("{key} {}", fingerprint(&out, hashes)?).as_bytes(),
    )?;
    Ok(true)
}

/// Native consumers must copy these files into their app bundle. A static
/// framework cannot carry the resources. Include each project dependency once.
pub fn stage_native(out: &Path, roots: &[PathBuf]) -> Res<bool> {
    let mut inputs = std::collections::BTreeMap::new();
    for root in roots {
        for file in files::list(root, &|_| true) {
            let rel = files::below(&file, root);
            if inputs.insert(rel.clone(), file).is_some() {
                return Err(format!("duplicate native Compose resource {rel}"));
            }
        }
    }
    // Recreate the tree on any difference, including file/directory
    // transitions. Empty directories from a removed asset must not survive.
    let hashes = files::Hashes::default();
    let entries = files::list_all(out);
    if out.is_dir() && entries.len() == inputs.len() {
        let mut same = true;
        for file in entries {
            let Some(src) = inputs.get(&files::below(&file, out)) else {
                same = false;
                break;
            };
            if hashes.of(src)? != hashes.of(&file)? {
                same = false;
                break;
            }
        }
        if same {
            return Ok(false);
        }
    }
    files::remove(out)?;
    fs::create_dir_all(out).map_err(files::err(out))?;
    for (rel, file) in inputs {
        compose_resources::copy_payload(&file, &out.join(rel), |_| {})?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_payloads_track_inputs_and_repair_corrupt_outputs() {
        let root = std::env::temp_dir().join(files::unique());
        files::write(
            &root.join("tandoor.xdl"),
            br#"project { name "sample", tools { kotlin "2.5.0" } }"#,
        )
        .unwrap();
        files::write(
            &root.join("lib/tandoor.xdl"),
            br#"jvmLibrary {
            composeResources { packageOfResClass "sample.resources" }
        }"#,
        )
        .unwrap();
        let input = root.join("lib/src/main/composeResources/files");
        let at = root.join("out");
        let shipped =
            at.join("compose-generated/resources/composeResources/sample.resources/files");
        let from = input.join("large");
        let to = shipped.join("large");
        let mut bytes = vec![0x81; 131_075];
        files::write(&from, &bytes).unwrap();
        let project = tandoor_xdl::load(&root, &[]).unwrap();
        let module = project.module(":lib").unwrap();
        let hashes = files::Hashes::new(&root, &at);
        let run = || {
            hashes.fresh();
            prepare(&root, module, &at, &hashes).unwrap()
        };
        assert!(run());
        assert!(!run());
        assert_eq!(fs::read(&to).unwrap(), bytes);
        bytes[65_536] ^= 1;
        files::write(&from, &bytes).unwrap();
        assert!(run());
        assert_eq!(fs::read(&to).unwrap(), bytes);
        bytes[131_074] ^= 1;
        files::write(&to, &bytes).unwrap();
        assert!(run());
        assert_eq!(fs::read(&to).unwrap(), fs::read(&from).unwrap());
        files::write(&input.join("second"), b"added").unwrap();
        assert!(run());
        assert_eq!(fs::read(shipped.join("second")).unwrap(), b"added");
        files::remove(&from).unwrap();
        assert!(run());
        assert!(!to.exists());
        assert!(!run());
        files::remove(&root).unwrap();
    }

    fn custom_fixture() -> (PathBuf, tandoor_xdl::Project) {
        let root = std::env::temp_dir().join(files::unique());
        files::write(
            &root.join("tandoor.xdl"),
            br#"project { name "sample", tools { kotlin "2.5.0" } }"#,
        )
        .unwrap();
        files::write(
            &root.join("lib/tandoor.xdl"),
            br#"kmpLibrary {
                jvm {}
                composeResources { packageOfResClass "sample.resources", sourceDirectory "art/shared" }
            }"#,
        )
        .unwrap();
        let project = tandoor_xdl::load(&root, &[]).unwrap();
        (root, project)
    }

    #[test]
    fn custom_tree_is_exclusive_and_invalidates_generated_outputs() {
        let (root, project) = custom_fixture();
        let mut module = project.module(":lib").unwrap().clone();
        let at = root.join("out");
        let shipped =
            at.join("compose-generated/resources/composeResources/sample.resources/files");
        let hashes = files::Hashes::new(&root, &at);
        let run = |m: &Module| {
            hashes.fresh();
            prepare(&root, m, &at, &hashes)
        };
        let input = root.join("lib/art/shared/files/item");
        files::write(&input, b"one").unwrap();
        assert!(
            prepare(&root, &module, &root.join("lib/art/shared"), &hashes)
                .unwrap_err()
                .contains("overlap")
        );
        assert!(run(&module).unwrap());
        assert!(!run(&module).unwrap());
        for set in ["commonMain", "androidMain", "jvmMain"] {
            let extra = root.join(format!("lib/src/{set}/composeResources"));
            fs::create_dir_all(&extra).unwrap();
            assert!(run(&module)
                .unwrap_err()
                .contains("unsupported Compose resource directory"));
            files::remove(&extra).unwrap();
        }
        files::remove(&input).unwrap();
        files::remove(&root.join("lib/art/shared")).unwrap();
        assert!(run(&module)
            .unwrap_err()
            .contains("missing Compose resources"));
        let next = root.join("lib/art/next/files");
        files::write(&next.join("item"), b"one").unwrap();
        // The tree bytes are identical. Changing the root alone must invalidate the stamp.
        module
            .features
            .compose_resources
            .as_mut()
            .unwrap()
            .source_directory = Some("art/next".into());
        assert!(run(&module).unwrap());
        files::write(&next.join("item"), b"two").unwrap();
        assert!(run(&module).unwrap());
        assert_eq!(fs::read(shipped.join("item")).unwrap(), b"two");
        fs::rename(next.join("item"), next.join("other")).unwrap();
        assert!(run(&module).unwrap());
        assert!(!shipped.join("item").exists());
        assert_eq!(fs::read(shipped.join("other")).unwrap(), b"two");
        assert!(!run(&module).unwrap());
        assert!(source(&root, &module, Some("art/../art/next")).is_err());
        files::remove(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_redirect_custom_inputs_or_hide_platform_trees() {
        use std::os::unix::fs::symlink;
        let (root, project) = custom_fixture();
        let module = project.module(":lib").unwrap();
        let at = root.join("out");
        let hashes = files::Hashes::default();
        let run = || prepare(&root, module, &at, &hashes);
        let tree = root.join("lib/art/shared/files");
        files::write(&tree.join("item"), b"one").unwrap();
        assert!(run().unwrap());
        let real = root.join("lib/art");
        let moved = root.join("other");
        fs::rename(&real, &moved).unwrap();
        symlink(&moved, &real).unwrap();
        assert!(run().unwrap_err().contains("symlink"));
        fs::remove_file(&real).unwrap();
        fs::rename(&moved, &real).unwrap();
        symlink(tree.join("item"), tree.join("link")).unwrap();
        assert!(run().unwrap_err().contains("unsupported Compose resource"));
        fs::remove_file(tree.join("link")).unwrap();
        let extra = root.join("lib/src/jvmMain/composeResources");
        fs::create_dir_all(extra.parent().unwrap()).unwrap();
        symlink(&moved, &extra).unwrap();
        assert!(run().unwrap_err().contains("symlink"));
        files::remove(&root).unwrap();
    }

    #[test]
    fn native_resources_follow_dependency_edits_and_reject_duplicates() {
        let tmp = std::env::temp_dir().join(files::unique());
        let a = tmp.join("a");
        let b = tmp.join("b");
        let out = tmp.join("out");
        files::write(&a.join("files/a"), b"one").unwrap();
        files::write(&b.join("files/b"), b"two").unwrap();
        let roots = [a.clone(), b.clone()];
        assert!(stage_native(&out, &roots).unwrap());
        assert!(!stage_native(&out, &roots).unwrap());
        assert_eq!(fs::read(out.join("files/b")).unwrap(), b"two");
        files::write(&out.join("files/b"), b"bad").unwrap();
        assert!(stage_native(&out, &roots).unwrap());
        assert_eq!(fs::read(out.join("files/b")).unwrap(), b"two");
        files::write(&b.join("files/b"), b"new").unwrap();
        assert!(stage_native(&out, &roots).unwrap());
        assert_eq!(fs::read(out.join("files/b")).unwrap(), b"new");
        files::write(&a.join("files/b"), b"bad").unwrap();
        assert!(stage_native(&out, &roots)
            .unwrap_err()
            .contains("duplicate"));
        files::remove(&a.join("files/b")).unwrap();
        files::remove(&a.join("files/a")).unwrap();
        files::write(&a.join("files/a/inner"), b"three").unwrap();
        assert!(stage_native(&out, &[a]).unwrap());
        assert!(!out.join("files/b").exists());
        assert_eq!(fs::read(out.join("files/a/inner")).unwrap(), b"three");
        files::remove(&tmp).unwrap();
    }
}
