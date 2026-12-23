//! Assets: files that go into the APK under `assets/` as they are.

use crate::error::{Error, Result};
use crate::{apk, packaging};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Merges asset folders. A later folder replaces files of an earlier one, so the order is the same as for resources:
/// libraries, modules, then the app's main, flavor, build type and generated folders.
/// Like Android's build, a file that ends in `.gz` is unpacked and loses this ending.
pub fn merge(layers: &[PathBuf], no_compress: &[String]) -> Result<Vec<apk::Entry>> {
    let mut all: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in layers {
        let mut here: BTreeMap<String, PathBuf> = BTreeMap::new();
        for (rel, path) in crate::walk(dir, &packaging::is_ignored)? {
            let name = rel.strip_suffix(".gz").unwrap_or(&rel).to_string();
            if let Some(old) = here.insert(name, path.clone()) {
                return Err(Error::at(&path, format!("this asset and {} have the same name in the app", old.display())));
            }
        }
        all.extend(here);
    }
    all.into_iter()
        .map(|(name, path)| {
            let source = if path.extension().is_some_and(|e| e == "gz") {
                let file = std::fs::File::open(&path).map_err(|e| Error::at(&path, e))?;
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut flate2::read::MultiGzDecoder::new(file), &mut data)
                    .map_err(|e| Error::at(&path, format!("cannot unpack this asset: {e}")))?;
                apk::Source::Bytes(data)
            } else {
                apk::Source::File(path)
            };
            let name = format!("assets/{name}");
            let stored = packaging::is_stored(&name, no_compress);
            Ok(apk::Entry { name, source, stored })
        })
        .collect()
}
