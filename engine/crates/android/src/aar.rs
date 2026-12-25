//! Android libraries (AAR files): unpacked once into a store folder and used from there.

use crate::error::{At, Error, Result};
use crate::zip::{Archive, Entry};
use crate::temp_beside;
use std::path::{Path, PathBuf};

/// An unpacked AAR. A part that the AAR does not have is `None`.
#[derive(Debug, Clone)]
pub struct Aar {
    pub dir: PathBuf,
    /// The package of its R class, from the manifest.
    pub package: String,
    pub manifest: PathBuf,
    /// classes.jar first, then libs/*.jar in name order.
    pub jars: Vec<PathBuf>,
    pub res: Option<PathBuf>,
    pub assets: Option<PathBuf>,
    /// Native libraries as `<abi>/<name>.so`.
    pub jni: Option<PathBuf>,
    pub r_txt: Option<PathBuf>,
    pub proguard: Option<PathBuf>,
    /// Which compileSdk and Android plugin the library asks for.
    pub metadata: Option<PathBuf>,
}

/// What Kiln uses. The rest (lint checks, annotations, sources) is left out; [`crate::prefab`] unpacks its own part.
fn wanted(name: &str) -> bool {
    matches!(name, "AndroidManifest.xml" | "classes.jar" | "R.txt" | "public.txt" | "proguard.txt" | "baseline-prof.txt")
        || name == "META-INF/com/android/build/gradle/aar-metadata.properties"
        || ["res/", "assets/", "jni/", "aidl/"].iter().any(|d| name.starts_with(d))
        || (name.starts_with("libs/") && name.ends_with(".jar"))
}

/// A path that stays below the folder it is unpacked into, on every system.
pub(crate) fn check_path(aar: &Path, e: &Entry) -> Result<()> {
    let name = e.name.strip_suffix('/').unwrap_or(&e.name);
    let bad = name.is_empty() || name.contains(['\\', '\0', ':']) || name.split('/').any(|p| matches!(p, "" | "." | ".."));
    if bad {
        return Err(Error::at(aar, format!("the entry \"{}\" has a path that is not allowed", e.name.escape_debug())));
    }
    if e.mode & 0o170000 == 0o120000 {
        return Err(Error::at(aar, format!("the entry {} is a link, which is not allowed", e.name)));
    }
    Ok(())
}

/// Unpacks `aar` into `dir` (for example `<store>/<checksum of the AAR>`) unless `dir` exists, and describes it.
/// The folder appears complete or not at all, also when several builds do this at the same time.
pub fn unpack(aar: &Path, dir: &Path) -> Result<Aar> {
    if !dir.is_dir() {
        let zip = Archive::open(aar)?;
        // Checked for all entries, also those that are not unpacked: a file that tries this is not to be used.
        for e in &zip.entries {
            check_path(aar, e)?;
        }
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).at(parent)?;
        }
        let temp = temp_beside(dir);
        let made = write_all(&zip, &temp).and_then(|()| describe(&temp, aar).map(drop));
        let moved = made.and_then(|()| std::fs::rename(&temp, dir).at(dir));
        if let Err(e) = moved {
            let _ = std::fs::remove_dir_all(&temp);
            if !dir.is_dir() {
                return Err(e);
            } // else another build was faster
        }
    }
    describe(dir, aar)
}

fn write_all(zip: &Archive, to: &Path) -> Result<()> {
    std::fs::create_dir(to).at(to)?;
    let mut last = PathBuf::new();
    for e in zip.entries.iter().filter(|e| !e.is_dir() && wanted(&e.name)) {
        let path = to.join(&e.name);
        let parent = path.parent().unwrap();
        if parent != last {
            std::fs::create_dir_all(parent).at(parent)?;
            last = parent.into();
        }
        // create_new: on a file system that ignores case, two entries could be one file.
        let mut f = std::fs::File::create_new(&path).map_err(|err| Error::at(&zip.path, format!("cannot unpack {}: {err}", e.name)))?;
        std::io::Write::write_all(&mut f, &zip.read(e)?).at(&path)?;
    }
    Ok(())
}

/// Describes a folder that [`unpack`] made.
fn describe(dir: &Path, aar: &Path) -> Result<Aar> {
    let some = |name: &str| Some(dir.join(name)).filter(|p| p.exists());
    let manifest = some("AndroidManifest.xml").ok_or_else(|| Error::at(aar, "this is not an Android library: AndroidManifest.xml is missing"))?;
    let mut jars: Vec<PathBuf> = some("classes.jar").into_iter().collect();
    if let Some(libs) = some("libs") {
        jars.extend(crate::walk(&libs, &|_, _| false)?.into_iter().map(|f| f.1));
    }
    Ok(Aar {
        package: package_of(&manifest)?,
        manifest,
        jars,
        res: some("res"),
        assets: some("assets"),
        jni: some("jni"),
        r_txt: some("R.txt"),
        proguard: some("proguard.txt"),
        metadata: some("META-INF/com/android/build/gradle/aar-metadata.properties"),
        dir: dir.into(),
    })
}

/// The `package` attribute of a manifest.
pub fn package_of(manifest: &Path) -> Result<String> {
    let text = std::fs::read_to_string(manifest).at(manifest)?;
    let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| Error::line(manifest, e.pos().row, format!("the XML is not valid: {e}")))?;
    let package = doc.root_element().attribute("package").filter(|p| !p.is_empty());
    package.map(String::from).ok_or_else(|| Error::at(manifest, "<manifest> has no package"))
}
