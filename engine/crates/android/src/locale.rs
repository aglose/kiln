//! Automatic per-app language preferences (`generateLocaleConfig`).
//!
//! Discovers packaged resource locales across the application and its transitive
//! dependencies, reads `unqualifiedResLocale` from `resources.properties` (or an
//! explicit `defaultLocale`), filters by `packaging.locales` (`localeFilters` /
//! `resConfigs`), and generates `_generated_res_locale_config.xml` matching AGP.

use crate::error::{At, Error, Result};
use crate::packaging;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// Resource name of the generated locale config XML (`@xml/_generated_res_locale_config`).
pub const GENERATED_NAME: &str = "_generated_res_locale_config";
/// Manifest attribute value injected on `<application android:localeConfig="...">`.
pub const MANIFEST_ATTR: &str = "@xml/_generated_res_locale_config";
/// Property file name in `res/` declaring `unqualifiedResLocale`.
pub const PROPERTIES_FILE: &str = "resources.properties";

/// Known Android non-locale qualifiers that happen to be 2-3 ASCII letters.
const NON_LOCALE_SHORT: &[&str] = &["car", "any", "all"];

/// Reads `unqualifiedResLocale` from `resources.properties` files in `res_dirs`.
/// Refuses conflicting values across multiple `resources.properties` files.
pub fn read_resources_properties(res_dirs: &[PathBuf]) -> Result<Option<String>> {
    let mut found: Option<(PathBuf, String)> = None;
    for dir in res_dirs {
        let path = dir.join(PROPERTIES_FILE);
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path).at(&path)?;
        let Some(raw) = parse_unqualified_res_locale(&text) else { continue };
        let locale = validate_locale(&raw).map_err(|e| Error::at(&path, e.0))?;
        if let Some((prev_path, prev_locale)) = &found {
            if *prev_locale != locale {
                return Err(Error::at(
                    &path,
                    format!(
                        "multiple {PROPERTIES_FILE} files specify different unqualifiedResLocale values ({prev_locale} in {} and {locale})",
                        prev_path.display()
                    ),
                ));
            }
        } else {
            found = Some((path, locale));
        }
    }
    Ok(found.map(|(_, loc)| loc))
}

/// Resolves the default locale from `resources.properties` and optional XDL `defaultLocale`.
/// Refuses missing, malformed, or conflicting definitions.
pub fn resolve_default_locale(res_dirs: &[PathBuf], configured: Option<&str>) -> Result<String> {
    let from_props = read_resources_properties(res_dirs)?;
    let from_xdl = configured.map(validate_locale).transpose()?;
    match (from_props, from_xdl) {
        (Some(p), Some(x)) if p != x => Err(Error::new(format!(
            "conflicting defaultLocale: tandoor.xdl says '{x}', but {PROPERTIES_FILE} says '{p}'"
        ))),
        (Some(p), _) => Ok(p),
        (None, Some(x)) => Ok(x),
        (None, None) => Err(Error::new(format!(
            "generateLocaleConfig requires unqualifiedResLocale in res/{PROPERTIES_FILE} or packaging.defaultLocale"
        ))),
    }
}

/// Parses `unqualifiedResLocale` from a Java `.properties` file.
pub fn parse_unqualified_res_locale(text: &str) -> Option<String> {
    let mut value = None;
    let mut logical = String::new();
    let mut continuing = false;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let piece = if continuing { line.trim_start_matches([' ', '\t', '\x0c']) } else { line };
        let trailing_backslashes = piece.bytes().rev().take_while(|&b| b == b'\\').count();
        if trailing_backslashes % 2 == 1 {
            logical.push_str(&piece[..piece.len() - 1]);
            continuing = true;
            continue;
        }
        logical.push_str(piece);
        continuing = false;
        let trimmed = logical.trim_start_matches([' ', '\t', '\x0c']);
        if !trimmed.is_empty() && !trimmed.starts_with(['#', '!']) {
            if let Some((k, v)) = split_property(trimmed) {
                if k == "unqualifiedResLocale" {
                    let v = v.trim();
                    value = (!v.is_empty()).then(|| v.to_string());
                }
            }
        }
        logical.clear();
    }
    value
}

fn split_property(line: &str) -> Option<(String, String)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut key = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            key.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if matches!(b, b'=' | b':' | b' ' | b'\t' | b'\x0c') {
            break;
        }
        key.push(b as char);
        i += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\x0c') {
        i += 1;
    }
    if i < bytes.len() && matches!(bytes[i], b'=' | b':') {
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\x0c') {
            i += 1;
        }
    }
    let val = unescape_property(&line[i..]);
    (!key.is_empty()).then_some((key, val))
}

fn unescape_property(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('f') => out.push('\x0c'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Validates and normalizes a BCP-47 locale tag (`language[-Script][-REGION]`) as AGP does.
pub fn validate_locale(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() || trimmed.contains(['_', '+']) {
        return Err(Error::new(format!("invalid locale '{raw}': expected BCP-47 tag such as en-US or zh-Hans")));
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(Error::new(format!("invalid locale '{raw}': expected BCP-47 tag such as en-US or zh-Hans")));
    }
    format_bcp47_parts(&parts, false)
        .ok_or_else(|| Error::new(format!("invalid locale '{raw}': expected BCP-47 tag such as en-US or zh-Hans")))
}

fn format_bcp47_parts(parts: &[&str], allow_variant: bool) -> Option<String> {
    let lang = *parts.first()?;
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let lang = lang.to_ascii_lowercase();
    let mut idx = 1;
    let mut script: Option<String> = None;
    if let Some(&p) = parts.get(idx) {
        if p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic()) {
            let mut s = p.to_ascii_lowercase();
            s[..1].make_ascii_uppercase();
            script = Some(s);
            idx += 1;
        }
    }
    let mut region: Option<String> = None;
    if let Some(&p) = parts.get(idx) {
        let is_alpha2 = p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic());
        let is_digit3 = p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit());
        if is_alpha2 || is_digit3 {
            region = Some(p.to_ascii_uppercase());
            idx += 1;
        }
    }
    if idx < parts.len() {
        if !allow_variant {
            return None;
        }
        // Optional BCP-47 variant subtag(s): 5-8 alnum or digit + 3 alnum.
        for &p in &parts[idx..] {
            let valid = (5..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric())
                || p.len() == 4 && p.as_bytes()[0].is_ascii_digit() && p.bytes().all(|b| b.is_ascii_alphanumeric());
            if !valid {
                return None;
            }
        }
    }
    let mut out = lang;
    if let Some(s) = script {
        out.push('-');
        out.push_str(&s);
    }
    if let Some(r) = region {
        out.push('-');
        out.push_str(&r);
    }
    Some(out)
}

fn is_pseudo_locale(tag: &str) -> bool {
    matches!(tag, "en-XA" | "ar-XB")
}

/// Extracts the BCP-47 locale from an Android `values-*` folder name, matching AGP's
/// `FolderConfiguration.getConfigFromQualifiers` + `LocaleQualifier`.
pub fn folder_locale(folder: &str) -> Option<String> {
    let rest = folder.strip_prefix("values-")?;
    qualifiers_locale(rest)
}

fn qualifiers_locale(qualifiers: &str) -> Option<String> {
    let parts: Vec<&str> = qualifiers.split('-').collect();
    let mut i = 0;
    // Skip optional mccNNN and mncNNN qualifiers preceding the locale slot.
    if let Some(p) = parts.get(i) {
        if let Some(digits) = p.strip_prefix("mcc") {
            if digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit()) {
                i += 1;
            }
        }
    }
    if let Some(p) = parts.get(i) {
        if let Some(digits) = p.strip_prefix("mnc") {
            if (1..=3).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
                i += 1;
            }
        }
    }
    let first = *parts.get(i)?;
    if let Some(bcp) = first.strip_prefix("b+") {
        let subtags: Vec<&str> = bcp.split('+').collect();
        let tag = format_bcp47_parts(&subtags, true)?;
        return (!is_pseudo_locale(&tag)).then_some(tag);
    }
    // Legacy Android language qualifier: 2 or 3 lowercase ASCII letters, excluding non-locale qualifiers like `car`.
    if !(2..=3).contains(&first.len())
        || !first.bytes().all(|b| b.is_ascii_lowercase())
        || NON_LOCALE_SHORT.contains(&first)
    {
        return None;
    }
    let mut tag = first.to_string();
    if let Some(next) = parts.get(i + 1) {
        if let Some(reg) = next.strip_prefix('r') {
            if reg.len() == 2 && reg.bytes().all(|b| b.is_ascii_uppercase()) {
                tag.push('-');
                tag.push_str(reg);
            }
        }
    }
    (!is_pseudo_locale(&tag)).then_some(tag)
}

/// Parses a locale entry from `packaging.locales` (`localeFilters` / `resConfigs`).
/// Non-locale resource configurations (densities, orientations, etc.) return `None`.
pub fn parse_filter_locale(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return None;
    }
    if trimmed.starts_with("b+") {
        return qualifiers_locale(trimmed);
    }
    // Legacy Android syntax such as `en-rUS` or `pt-rBR`.
    if trimmed.contains("-r") {
        return qualifiers_locale(trimmed);
    }
    // Reject known non-locale resConfigs entries (e.g. `car`, `hdpi`, `nodpi`, `land`, `v21`).
    if NON_LOCALE_SHORT.contains(&trimmed) {
        return None;
    }
    validate_locale(trimmed).ok().filter(|t| !is_pseudo_locale(t))
}

/// Discovers packaged resource locales from non-empty `values-*` folders across `res_dirs`.
pub fn discover_locales(res_dirs: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut locales = BTreeSet::new();
    for dir in res_dirs {
        if !dir.is_dir() {
            continue;
        }
        let mut entries: Vec<_> = std::fs::read_dir(dir).at(dir)?.collect::<std::io::Result<Vec<_>>>().at(dir)?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if !std::fs::metadata(&path).at(&path)?.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().into_string().ok() else { continue };
            let Some(locale) = folder_locale(&name) else { continue };
            // AGP only considers non-empty values-* directories.
            if !crate::walk(&path, &packaging::is_ignored)?.is_empty() {
                locales.insert(locale);
            }
        }
    }
    Ok(locales)
}

/// Resolves the final deterministic list of locales for `_generated_res_locale_config.xml`.
/// `default_locale` is always included first, followed by remaining locales in sorted order.
pub fn resolve_locales(discovered: &BTreeSet<String>, default_locale: &str, filters: &[String]) -> Result<Vec<String>> {
    let default_locale = validate_locale(default_locale)?;
    let filter_set: BTreeSet<String> = filters.iter().filter_map(|f| parse_filter_locale(f)).collect();
    let mut out = vec![default_locale.clone()];
    for locale in discovered {
        if *locale == default_locale {
            continue;
        }
        if filter_set.is_empty() || filter_set.contains(locale) {
            out.push(locale.clone());
        }
    }
    Ok(out)
}

/// Formats `_generated_res_locale_config.xml` matching AGP's `LocaleConfigGeneratorKt.writeLocaleConfig`.
pub fn generate_xml(locales: &[String], default_locale: Option<&str>) -> String {
    let mut xml = String::new();
    match default_locale.filter(|d| !d.trim().is_empty()) {
        Some(default) => writeln!(
            xml,
            r#"<locale-config xmlns:android="http://schemas.android.com/apk/res/android" android:defaultLocale="{default}">"#
        )
        .unwrap(),
        None => writeln!(xml, r#"<locale-config xmlns:android="http://schemas.android.com/apk/res/android">"#).unwrap(),
    }
    for locale in locales {
        writeln!(xml, r#"    <locale android:name="{locale}"/>"#).unwrap();
    }
    xml.push_str("</locale-config>\n");
    xml
}

/// Generates the locale config resource files matching AGP 9.x `GenerateLocaleConfigTask`.
///
/// When `compile_sdk >= 35`, `xml/_generated_res_locale_config.xml` includes `android:defaultLocale`
/// and (if `min_sdk <= 35`) `xml-v35/_generated_res_locale_config.xml` omits it, matching AGP.
/// Below `compile_sdk 35`, only `xml/_generated_res_locale_config.xml` without `android:defaultLocale` is emitted.
pub fn generate_files(locales: &[String], default_locale: &str, compile_sdk: i64, min_sdk: i64) -> Vec<(String, String)> {
    let xml_path = format!("xml/{GENERATED_NAME}.xml");
    if compile_sdk >= 35 {
        let mut files = vec![(xml_path, generate_xml(locales, Some(default_locale)))];
        if min_sdk <= 35 {
            files.push((format!("xml-v35/{GENERATED_NAME}.xml"), generate_xml(locales, None)));
        }
        files
    } else {
        vec![(xml_path, generate_xml(locales, None))]
    }
}

/// Returns all `resources.properties` files existing inside `res_dirs`, in deterministic order.
pub fn properties_files(res_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![];
    for dir in res_dirs {
        let p = dir.join(PROPERTIES_FILE);
        if p.is_file() {
            out.push(p);
        }
    }
    out
}

/// Returns true if `path` is a `resources.properties` metadata file directly under a `res` folder.
pub fn is_resources_properties(rel: &str) -> bool {
    rel == PROPERTIES_FILE
}

/// Helper for inspecting a single directory's `resources.properties` path.
pub fn has_properties(res_dir: &Path) -> bool {
    res_dir.join(PROPERTIES_FILE).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_folder_locales_matching_agp() {
        assert_eq!(folder_locale("values-fr").as_deref(), Some("fr"));
        assert_eq!(folder_locale("values-pt-rBR").as_deref(), Some("pt-BR"));
        assert_eq!(folder_locale("values-zh-rCN").as_deref(), Some("zh-CN"));
        assert_eq!(folder_locale("values-b+sr+Latn").as_deref(), Some("sr-Latn"));
        assert_eq!(folder_locale("values-b+zh+Hans+CN").as_deref(), Some("zh-Hans-CN"));
        assert_eq!(folder_locale("values-b+es+419").as_deref(), Some("es-419"));
        assert_eq!(folder_locale("values-mcc310-mnc004-fr-rCA-night-v24").as_deref(), Some("fr-CA"));
        assert_eq!(folder_locale("values-fil-v21").as_deref(), Some("fil"));
        // Non-locale and pseudo-locale folders are ignored.
        for folder in [
            "values",
            "values-night",
            "values-v21",
            "values-sw600dp",
            "values-land",
            "values-car",
            "values-hdpi",
            "values-en-rXA",
            "values-ar-rXB",
            "drawable-fr",
        ] {
            assert_eq!(folder_locale(folder), None, "{folder}");
        }
    }

    #[test]
    fn validates_bcp47_locales_strictly() {
        assert_eq!(validate_locale("en").unwrap(), "en");
        assert_eq!(validate_locale("en-us").unwrap(), "en-US");
        assert_eq!(validate_locale("zh-hans-cn").unwrap(), "zh-Hans-CN");
        assert_eq!(validate_locale("es-419").unwrap(), "es-419");
        assert_eq!(validate_locale("fil").unwrap(), "fil");
        for bad in ["", "e", "engl", "en_US", "en-USA", "en-12", "en-US-extra", "123", "b+en+US"] {
            assert!(validate_locale(bad).is_err(), "expected invalid: {bad}");
        }
    }

    #[test]
    fn reads_and_validates_resources_properties() {
        assert_eq!(
            parse_unqualified_res_locale("# comment\nunqualifiedResLocale = en-US\n").as_deref(),
            Some("en-US")
        );
        assert_eq!(parse_unqualified_res_locale("! comment\nunqualifiedResLocale: fr\n").as_deref(), Some("fr"));
        assert_eq!(parse_unqualified_res_locale("other=1\n"), None);

        let root = std::env::temp_dir().join(format!("tandoor-locale-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let d1 = root.join("main/res");
        let d2 = root.join("flavor/res");
        std::fs::create_dir_all(d1.join("values-fr")).unwrap();
        std::fs::create_dir_all(d1.join("values-de")).unwrap();
        std::fs::create_dir_all(d2.join("values-es-rMX")).unwrap();
        std::fs::write(d1.join("values-fr/strings.xml"), "<resources/>").unwrap();
        // values-de is intentionally empty and must not be discovered.
        std::fs::write(d2.join("values-es-rMX/strings.xml"), "<resources/>").unwrap();
        std::fs::write(d1.join("resources.properties"), "unqualifiedResLocale=en-US\n").unwrap();

        let dirs = vec![d1.clone(), d2.clone()];
        let discovered = discover_locales(&dirs).unwrap();
        assert_eq!(discovered.into_iter().collect::<Vec<_>>(), vec!["es-MX", "fr"]);
        assert_eq!(resolve_default_locale(&dirs, None).unwrap(), "en-US");
        assert_eq!(resolve_default_locale(&dirs, Some("en-us")).unwrap(), "en-US");
        assert!(resolve_default_locale(&dirs, Some("fr")).is_err());

        // Conflicting resources.properties files are refused.
        std::fs::write(d2.join("resources.properties"), "unqualifiedResLocale=fr\n").unwrap();
        assert!(resolve_default_locale(&dirs, None).unwrap_err().0.contains("different unqualifiedResLocale"));

        // Filtering keeps defaultLocale even when not listed in localeFilters, and ignores non-locale resConfigs.
        let discovered = BTreeSet::from(["de".into(), "es-MX".into(), "fr".into()]);
        let kept = resolve_locales(&discovered, "en-US", &["xhdpi".into(), "fr".into(), "es-rMX".into()]).unwrap();
        assert_eq!(kept, vec!["en-US", "es-MX", "fr"]);

        let files36 = generate_files(&kept, "en-US", 36, 24);
        assert_eq!(files36.len(), 2);
        assert_eq!(files36[0].0, "xml/_generated_res_locale_config.xml");
        assert!(files36[0].1.contains(r#"android:defaultLocale="en-US""#));
        assert_eq!(files36[1].0, "xml-v35/_generated_res_locale_config.xml");
        assert!(!files36[1].1.contains("defaultLocale"));

        let files34 = generate_files(&kept, "en-US", 34, 24);
        assert_eq!(files34.len(), 1);
        assert!(!files34[0].1.contains("defaultLocale"));

        std::fs::remove_dir_all(&root).unwrap();
    }
}
