//! Prepare Compose Multiplatform 1.13 runtime resources and Kotlin accessors.
//! The generator writes to an empty staging directory owned by the caller.
use crate::{engine::Res, files};
use tandoor_resolve::net::base64;
use roxmltree::{Document, Node};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};

// CVR tag / resource ID prefix, Kotlin object, runtime class, accessor file prefix.
const TYPES: [(&str, &str, &str, &str); 5] = [
    ("drawable", "drawable", "DrawableResource", "Drawable"),
    ("string", "string", "StringResource", "String"),
    ("string-array", "array", "StringArrayResource", "Array"),
    ("plurals", "plurals", "PluralStringResource", "Plurals"),
    ("font", "font", "FontResource", "Font"),
];

struct Item {
    path: String,
    qualifiers: String,
    hash: i32,
    offset: i64,
    size: i64,
}

#[derive(Default)]
struct Resources(BTreeMap<String, BTreeMap<String, Vec<Item>>>);

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.bytes().any(|c| c != b'_')
}

impl Resources {
    fn add(&mut self, kind: &str, key: &str, item: Item) -> Res {
        let mut name = key.replace('-', "_");
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            name.insert(0, '_');
        }
        if !identifier(&name) {
            return Err(format!(
                "unsupported Compose resource name {key:?} in {}",
                item.path
            ));
        }
        let variants = self
            .0
            .entry(kind.into())
            .or_default()
            .entry(name.clone())
            .or_default();
        if variants.iter().any(|v| v.qualifiers == item.qualifiers) {
            return Err(format!(
                "duplicate Compose resource {kind}:{name} in {}",
                item.path
            ));
        }
        variants.push(item);
        Ok(())
    }
}

fn qualifiers(dir: &str) -> Res<String> {
    let mut parts = BTreeMap::new();
    for q in dir.split('-').skip(1) {
        let (kind, value) = match q {
            "dark" | "light" => (0, format!("ThemeQualifier.{}", q.to_ascii_uppercase())),
            "ldpi" | "mdpi" | "hdpi" | "xhdpi" | "xxhdpi" | "xxxhdpi" => {
                (1, format!("DensityQualifier.{}", q.to_ascii_uppercase()))
            }
            _ if (2..=3).contains(&q.len()) && q.bytes().all(|b| b.is_ascii_lowercase()) => {
                (2, format!("LanguageQualifier(\"{q}\")"))
            }
            _ if q.starts_with('r')
                && ((q.len() == 3 && q[1..].bytes().all(|b| b.is_ascii_uppercase()))
                    || (q.len() == 4 && q[1..].bytes().all(|b| b.is_ascii_digit()))) =>
            {
                (3, format!("RegionQualifier(\"{}\")", &q[1..]))
            }
            _ => return Err(format!("unsupported Compose resource qualifier in {dir}")),
        };
        if parts.insert(kind, value).is_some() {
            return Err(format!("duplicate Compose resource qualifier in {dir}"));
        }
    }
    if parts.contains_key(&3) && !parts.contains_key(&2) {
        return Err(format!("Compose resource region needs a language in {dir}"));
    }
    Ok(parts.into_values().collect::<Vec<_>>().join(", "))
}

// Compose encodes textContent as UTF-8 after interpreting its own limited
// escapes. Work in UTF-16 for escaped supplementary code points.
fn encoded(node: Node) -> Res<String> {
    let text: String = node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|n| n.text())
        .collect();
    if !text.contains('\\') {
        return Ok(base64(text.as_bytes()));
    }
    let mut units = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let c = match (c, chars.peek()) {
            ('\\', Some('u')) => {
                chars.next();
                let mut unit = 0u16;
                for _ in 0..4 {
                    let hex = chars.next().and_then(|c| c.to_digit(16));
                    unit = unit * 16 + hex.ok_or("invalid Compose Unicode escape")? as u16;
                }
                units.push(unit);
                continue;
            }
            ('\\', Some('\\' | 'n' | 't')) => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                _ => '\\',
            },
            _ => c,
        };
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    Ok(base64(
        String::from_utf16(&units)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    ))
}

fn value(node: Node) -> Res<String> {
    let kind = node.tag_name().name();
    match kind {
        "string" => return encoded(node),
        "plurals" | "string-array" => {}
        _ => return Err(format!("unsupported Compose values element {kind}")),
    }
    let mut values = Vec::new();
    let mut seen = BTreeSet::new();
    for child in node.children().filter(Node::is_element) {
        if !child.has_tag_name("item") {
            return Err(format!("expected item inside {kind}"));
        }
        let text = encoded(child)?;
        if kind == "plurals" {
            let quantity = child
                .attribute("quantity")
                .unwrap_or_default()
                .to_ascii_uppercase();
            if !matches!(
                quantity.as_str(),
                "ZERO" | "ONE" | "TWO" | "FEW" | "MANY" | "OTHER"
            ) || !seen.insert(quantity.clone())
            {
                return Err(format!("invalid or duplicate plural quantity {quantity:?}"));
            }
            values.push(format!("{quantity}:{text}"));
        } else {
            values.push(text);
        }
    }
    Ok(values.join(","))
}

fn cvr(xml: &str, path: &str, qualifiers: &str, entries: &mut Resources) -> Res<String> {
    let doc = Document::parse(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    if !root.has_tag_name("resources") {
        return Err("expected a resources root element".into());
    }
    let mut records = Vec::new();
    for node in root.children().filter(Node::is_element) {
        let kind = node.tag_name().name();
        let key = node
            .attribute("name")
            .ok_or("missing Compose resource name")?;
        let content = value(node)?;
        // JVM String.hashCode of the ASCII encoded value (without key or tag).
        let hash = content
            .bytes()
            .fold(0i32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
        records.push((format!("{kind}|{key}|{content}"), kind, key, hash));
    }
    // Sort whole records, including separators. Offsets count bytes from
    // the start of the file and lengths exclude the terminating newline.
    records.sort_unstable();
    let mut out = String::from("version:0\n");
    for (line, kind, key, hash) in records {
        entries.add(
            kind,
            key,
            Item {
                path: path.into(),
                qualifiers: qualifiers.into(),
                hash,
                offset: out.len() as i64,
                size: line.len() as i64,
            },
        )?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

pub(super) fn children(dir: &Path) -> Res<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(files::err(dir))? {
        let entry = entry.map_err(files::err(dir))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "invalid UTF-8 resource filename")?;
        // Gradle excludes Finder metadata. Other dot files can reach the
        // runtime archives, but Tandoor's packaging omits hidden paths.
        let ty = entry.file_type().map_err(files::err(&entry.path()))?;
        if name == ".DS_Store" && ty.is_file() {
            continue;
        }
        if name.starts_with('.') || name.contains('\\') {
            return Err(format!(
                "unsupported Compose resource path {}",
                entry.path().display()
            ));
        }
        if !(ty.is_file() || ty.is_dir()) {
            return Err(format!(
                "unsupported Compose resource {}",
                entry.path().display()
            ));
        }
        names.push(name);
    }
    names.sort_unstable();
    Ok(names)
}

/// Copy an unmodified payload with bounded memory. As in files::write, only
/// publish a complete file. Neither executable bits nor links come from src.
pub(super) fn copy_payload(src: &Path, dest: &Path, mut inspect: impl FnMut(&[u8])) -> Res {
    let mut input =
        BufReader::with_capacity(64 * 1024, fs::File::open(src).map_err(files::err(src))?);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(files::err(parent))?;
    }
    let tmp = dest.with_file_name(format!(".{}.new", files::unique()));
    let mut output = fs::File::create_new(&tmp).map_err(files::err(&tmp))?;
    let result = (|| {
        loop {
            let bytes = input.fill_buf().map_err(files::err(src))?;
            if bytes.is_empty() {
                break;
            }
            inspect(bytes);
            output.write_all(bytes).map_err(files::err(&tmp))?;
            let len = bytes.len();
            input.consume(len);
        }
        drop(output);
        fs::rename(&tmp, dest).map_err(files::err(dest))
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn copy_files(src: &Path, dest: &Path) -> Res {
    for name in children(src)? {
        let path = src.join(&name);
        let out = dest.join(&name);
        if path.is_dir() {
            copy_files(&path, &out)?;
        } else {
            copy_payload(&path, &out, |_| {})?;
        }
    }
    Ok(())
}

fn prepare(src: &Path, root: &Path, set: &str) -> Res<Resources> {
    let mut entries = Resources::default();
    for dir in children(src)? {
        let folder = src.join(&dir);
        if dir == "files" {
            copy_files(&folder, &root.join(&dir))?;
            continue;
        }
        let kind = dir.split('-').next().unwrap();
        if !matches!(kind, "drawable" | "font" | "values") {
            return Err(format!(
                "unsupported Compose resource directory {}",
                folder.display()
            ));
        }
        let qualifiers = qualifiers(&dir)?;
        for name in children(&folder)? {
            let file = folder.join(&name);
            // Only these names, validated package components and resource
            // identifiers ever appear in generated Kotlin string literals.
            if !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            {
                return Err(format!(
                    "unsupported Compose resource path {}",
                    file.display()
                ));
            }
            if kind == "values" {
                let stem = name
                    .strip_suffix(".xml")
                    .ok_or_else(|| format!("expected XML in {}", folder.display()))?;
                let path = format!("{dir}/{stem}.{set}.cvr");
                let xml = fs::read_to_string(&file).map_err(files::err(&file))?;
                let data = cvr(&xml, &path, &qualifiers, &mut entries)
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                files::write(&root.join(path), data.as_bytes())?;
            } else {
                let path = format!("{dir}/{name}");
                // JVM Arrays.hashCode(byte[]) treats bytes as signed. Carry
                // the accumulator across chunks of the file being shipped.
                let mut hash = 1i32;
                copy_payload(&file, &root.join(&path), |bytes| {
                    hash = bytes.iter().fold(hash, |h, &b| {
                        h.wrapping_mul(31).wrapping_add(b as i8 as i32)
                    });
                })?;
                let stem = name
                    .rsplit_once('.')
                    .map_or(name.as_str(), |(stem, _)| stem);
                entries.add(
                    kind,
                    stem,
                    Item {
                        path,
                        qualifiers: qualifiers.clone(),
                        hash,
                        offset: -1,
                        size: -1,
                    },
                )?;
            }
        }
    }
    Ok(entries)
}

/// `src` is one commonMain (or plain JVM main) composeResources directory.
/// Keep generated platform declarations separate for Kotlin fragment mapping.
pub fn generate(
    src: &Path,
    dest: &Path,
    package: &str,
    class_name: &str,
    public: bool,
    multiplatform: bool,
) -> Res {
    if !identifier(class_name) || !package.split('.').all(identifier) {
        return Err(format!(
            "invalid Compose resource class {package}.{class_name}"
        ));
    }
    let set = if multiplatform { "commonMain" } else { "main" };
    let prefix = if multiplatform { "CommonMain" } else { "Main" };
    let vis = if public { "public" } else { "internal" };
    let dir = format!("composeResources/{package}/");
    let literal = std::env::var_os("TEST_LITERAL").is_some();
    let mut entries = prepare(src, &dest.join("resources").join(&dir), set)?;
    let common = dest.join("common");
    let header = format!("@file:OptIn(org.jetbrains.compose.resources.InternalResourceApi::class)\npackage {package}\n\nimport org.jetbrains.compose.resources.*\n\n");
    let mut res = format!("{header}{vis} object {class_name} {{\n  public suspend fun readBytes(path: String): ByteArray = readResourceBytes(\"{dir}\" + path)\n  public fun getUri(path: String): String = getResourceUri(\"{dir}\" + path)\n");
    let mut expect = header.clone();
    let mut actual = header.clone();
    for (kind, field, ty, stem) in TYPES {
        res.push_str(&format!("  public object {field}\n"));
        let signature = format!("val {class_name}.all{ty}s: Map<String, {ty}>");
        if multiplatform {
            expect.push_str(&format!("{vis} expect {signature}\n"));
        }
        let modifier = if multiplatform { "actual " } else { "" };
        actual.push_str(&format!(
            "{vis} {modifier}{signature} by lazy {{\n  val map = mutableMapOf<String, {ty}>()\n"
        ));

        let groups: Vec<_> = entries
            .0
            .remove(kind)
            .unwrap_or_default()
            .into_iter()
            .collect();
        // Compose splits every hundred accessors. Bound JVM method sizes
        // and keep the same file facade names for downstream consumers.
        for (index, chunk) in groups.chunks(100).enumerate() {
            let collector = format!("_collect{prefix}{stem}{index}Resources");
            actual.push_str(&format!("  {collector}(map)\n"));
            let mut code = format!("{header}private const val MD: String = \"{dir}\"\n");
            let mut collect = format!("\n@InternalResourceApi\ninternal fun {collector}(map: MutableMap<String, {ty}>) {{\n");
            for (name, variants) in chunk {
                // Relative path order puts qualified alternatives ahead of
                // the default. Include their content in the aggregate hash.
                let mut ordered: Vec<_> = variants.iter().collect();
                ordered.sort_by_key(|v| &v.path);
                let hash = ordered
                    .iter()
                    .fold(0i32, |h, v| h.wrapping_mul(31).wrapping_add(v.hash));
                let key = if matches!(kind, "drawable" | "font") {
                    String::new()
                } else {
                    format!("\"{name}\", ")
                };
                code.push_str(&format!("\n@delegate:ResourceContentHash({hash})\n{vis} val {class_name}.{field}.`{name}`: {ty} by lazy {{\n  {ty}(\"{kind}:{name}\", {key}setOf(\n"));
                for item in ordered {
                    if literal {
                        code.push_str(&format!(
                            "    ResourceItem(setOf({}), \"{dir}{}\", {}, {}),\n",
                            item.qualifiers, item.path, item.offset, item.size
                        ));
                        continue;
                    }
                    code.push_str(&format!(
                        "    ResourceItem(setOf({}), MD + \"{}\", {}, {}),\n",
                        item.qualifiers, item.path, item.offset, item.size
                    ));
                }
                code.push_str("  ))\n}\n");
                collect.push_str(&format!(
                    "  map.put(\"{name}\", {class_name}.{field}.`{name}`)\n"
                ));
            }
            code.push_str(&collect);
            code.push_str("}\n");
            files::write(
                &common.join(format!("{stem}{index}.{set}.kt")),
                code.as_bytes(),
            )?;
        }
        actual.push_str("  map\n}\n\n");
    }
    res.push_str("}\n");
    files::write(&common.join(format!("{class_name}.kt")), res.as_bytes())?;
    if multiplatform {
        files::write(
            &common.join("ExpectResourceCollectors.kt"),
            expect.as_bytes(),
        )?;
    }
    files::write(
        &dest.join("actual/ActualResourceCollectors.kt"),
        actual.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_asset_streaming() {
        use std::io::Read;

        // Keep both the fixture and its verifier bounded when profiling RSS.
        let blocks = if std::env::var("TANDOOR_COMPOSE_STRESS").as_deref() == Ok("1") {
            2048
        } else {
            3
        };
        let block: Vec<u8> = (0..=255).cycle().take(64 * 1024).collect();
        let tmp = std::env::temp_dir().join(files::unique());
        let src = tmp.join("src");
        let out = tmp.join("out");
        fs::create_dir_all(src.join("files")).unwrap();
        let mut input = fs::File::create(src.join("files/blob")).unwrap();
        for _ in 0..blocks {
            input.write_all(&block).unwrap();
        }
        drop(input);
        generate(&src, &out, "test.pkg", "Res", true, true).unwrap();
        let path = out.join("resources/composeResources/test.pkg/files/blob");
        let mut output = fs::File::open(path).unwrap();
        let mut actual = vec![0; block.len()];
        for index in 0..blocks {
            output.read_exact(&mut actual).unwrap();
            assert!(actual == block, "raw asset differs in block {index}");
        }
        assert_eq!(output.read(&mut actual).unwrap(), 0);
        files::remove(&tmp).unwrap();
    }

    #[test]
    fn binary_resource_hash_and_bytes_span_multiple_reads() {
        let tmp = std::env::temp_dir().join(files::unique());
        let src = tmp.join("src");
        let out = tmp.join("out");
        let bytes: Vec<u8> = (0..=255).cycle().take(131_075).collect();
        files::write(&src.join("drawable/icon.png"), &bytes).unwrap();
        files::write(&src.join("font/empty.ttf"), &[]).unwrap();
        let entries = prepare(&src, &out, "commonMain").unwrap();
        // java.util.Arrays.hashCode of the repeating signed byte sequence.
        assert_eq!(entries.0["drawable"]["icon"][0].hash, 580_875_392);
        assert_eq!(entries.0["font"]["empty"][0].hash, 1);
        assert_eq!(fs::read(out.join("drawable/icon.png")).unwrap(), bytes);
        assert!(fs::read(out.join("font/empty.ttf")).unwrap().is_empty());
        files::remove(&tmp).unwrap();
    }

    #[test]
    fn failed_resource_copy_preserves_destination_and_removes_temporary_file() {
        let tmp = std::env::temp_dir().join(files::unique());
        let dest = tmp.join("out/icon");
        files::write(&dest, b"original").unwrap();
        // A directory cannot supply a stream of file bytes.
        assert!(copy_payload(&tmp, &dest, |_| {}).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        assert_eq!(files::list_all(&tmp), vec![dest]);
        files::remove(&tmp).unwrap();
    }

    #[test]
    fn compose_value_records_keep_file_offsets_and_escapes() {
        let xml = r#"<resources>
          <string name="book">é&amp;\n\t\uD83D\uDE00\\n</string>
          <string name="book_more">More</string>
          <plurals name="count"><item quantity="one">One</item><item quantity="other">Many</item></plurals>
          <string-array name="days"><item>Mon</item><item>Tue</item></string-array>
        </resources>"#;
        let mut entries = Resources::default();
        let bytes = cvr(xml, "values/strings.commonMain.cvr", "", &mut entries).unwrap();
        let encoded = base64("é&\n\t😀\\n".as_bytes());
        assert_eq!(bytes, format!("version:0\nplurals|count|ONE:T25l,OTHER:TWFueQ==\nstring-array|days|TW9u,VHVl\nstring|book_more|TW9yZQ==\nstring|book|{encoded}\n"));
        let item = &entries.0["string"]["book"][0];
        assert_eq!(
            &bytes[item.offset as usize..(item.offset + item.size) as usize],
            format!("string|book|{encoded}")
        );
    }

    #[test]
    fn compose_files_locales_and_public_collectors() {
        let tmp = std::env::temp_dir().join(files::unique());
        let src = tmp.join("src");
        let out = tmp.join("out");
        files::write(&src.join("drawable/icon.xml"), b"icon").unwrap();
        files::write(&src.join("drawable-dark/icon.xml"), b"dark").unwrap();
        files::write(&src.join("font/body.ttf"), &[255, 0]).unwrap();
        files::write(&src.join("files/data/about.json"), b"{}").unwrap();
        for (dir, text) in [("values", "Bookmark"), ("values-de", "Lesezeichen")] {
            let xml =
                format!("<resources><string name=\"action_bookmark\">{text}</string></resources>");
            files::write(&src.join(dir).join("strings.xml"), xml.as_bytes()).unwrap();
        }
        generate(&src, &out, "example.ui", "UiRes", true, true).unwrap();
        let shipped = out.join("resources/composeResources/example.ui");
        assert_eq!(
            fs::read(shipped.join("files/data/about.json")).unwrap(),
            b"{}"
        );
        assert_eq!(fs::read(shipped.join("font/body.ttf")).unwrap(), [255, 0]);
        assert_eq!(
            fs::read(shipped.join("values/strings.commonMain.cvr")).unwrap(),
            b"version:0\nstring|action_bookmark|Qm9va21hcms=\n"
        );
        let read = |name: &str| fs::read_to_string(out.join(name)).unwrap();
        assert!(read("common/ExpectResourceCollectors.kt")
            .contains("public expect val UiRes.allFontResources"));
        assert!(read("actual/ActualResourceCollectors.kt")
            .contains("public actual val UiRes.allStringResources"));
        assert!(read("common/Drawable0.commonMain.kt").contains("ThemeQualifier.DARK"));
        let accessors = read("common/String0.commonMain.kt");
        assert!(accessors.contains("LanguageQualifier(\"de\")"));
        // Compose 1.13 hashes the localized value before the unqualified fallback.
        assert!(accessors.contains("@delegate:ResourceContentHash(-2077285337)"));
        assert!(accessors.contains("values/strings.commonMain.cvr\", 10, 35"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn plain_jvm_collectors_and_chunk_boundaries() {
        let tmp = std::env::temp_dir().join(files::unique());
        let src = tmp.join("src");
        let out = tmp.join("out");
        let strings: String = (0..101)
            .map(|i| format!("<string name=\"a{i:03}\">x</string>"))
            .collect();
        files::write(
            &src.join("values/x.xml"),
            format!("<resources>{strings}</resources>").as_bytes(),
        )
        .unwrap();
        generate(&src, &out, "sample", "Res", false, false).unwrap();
        assert!(!out.join("common/ExpectResourceCollectors.kt").exists());
        let actual = fs::read_to_string(out.join("actual/ActualResourceCollectors.kt")).unwrap();
        assert!(actual.contains("internal val Res.allStringResources"));
        assert!(actual.contains("_collectMainString1Resources(map)"));
        let end = fs::read_to_string(out.join("common/String1.main.kt")).unwrap();
        assert!(end.contains("string:a100") && !end.contains("string:a099"));
        assert!(end.contains("values/x.main.cvr"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn refuses_unsupported_and_duplicate_resources() {
        for dir in [
            "drawable-dark-light",
            "values-rUS",
            "values-english",
            "font-xxhdpi-mdpi",
        ] {
            assert!(qualifiers(dir).is_err(), "{dir}");
        }
        assert_eq!(
            qualifiers("values-en-rGB").unwrap(),
            "LanguageQualifier(\"en\"), RegionQualifier(\"GB\")"
        );
        for body in [
            r#"<color name="a">black</color>"#,
            r#"<string name="a-b">a</string><string name="a_b">b</string>"#,
            r#"<string name="a$">a</string>"#,
            r#"<plurals name="b"><item quantity="each">X</item></plurals>"#,
            r#"<plurals name="b"><item quantity="one">X</item><item quantity="one">Y</item></plurals>"#,
        ] {
            let xml = format!("<resources>{body}</resources>");
            assert!(
                cvr(
                    &xml,
                    "values/x.commonMain.cvr",
                    "",
                    &mut Resources::default()
                )
                .is_err(),
                "{body}"
            );
        }
    }

    #[test]
    fn rejects_hidden_payloads_and_unsafe_kotlin_literals() {
        let tmp = std::env::temp_dir().join(files::unique());
        let out = tmp.join("out");
        let src = tmp.join("src");
        for name in [
            ".gitkeep",
            "files/.hidden",
            "drawable/bad$name.xml",
            "values/bad\"name.xml",
        ] {
            let path = src.join(name);
            files::write(&path, b"").unwrap();
            let error = generate(&src, &out, "sample", "Res", true, true).unwrap_err();
            assert!(error.contains(name), "{error}");
            fs::remove_file(path).unwrap();
        }
        assert!(generate(&src, &out, "bad.$pkg", "Res", true, true).is_err());
        assert!(generate(&src, &out, "sample", "Bad\"Name", true, true).is_err());
        files::write(&src.join(".DS_Store"), b"").unwrap();
        generate(&src, &out, "sample", "Res", true, true).unwrap();
        assert!(!out
            .join("resources/composeResources/sample/.DS_Store")
            .exists());
        fs::remove_dir_all(tmp).unwrap();
    }
}
