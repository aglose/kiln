//! Needs the real aapt2 and a platform, so these tests run only when asked for:
//! TANDOOR_AAPT2_JAR=….jar TANDOOR_ANDROID_JAR=…/android.jar cargo test -p tandoor-android --test aapt2 -- --ignored

mod common;
use common::Dir;
use tandoor_android::aapt2::{list_res, unpack, Aapt2, Link};
use tandoor_android::apk::linked_resources;
use tandoor_android::symbols::{Table, Type};
use std::path::PathBuf;

fn var(name: &str) -> PathBuf {
    std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")).into()
}

#[test]
#[ignore = "needs TANDOOR_AAPT2_JAR and TANDOOR_ANDROID_JAR"]
fn compiles_links_and_survives_errors() {
    let d = Dir::new();
    let aapt = Aapt2::new(&unpack(&var("TANDOOR_AAPT2_JAR"), &d.join("store")).unwrap(), 2);
    // A folder with a space, which a list file for aapt2 could not express.
    d.file("my lib/res/values/v.xml", "<resources><string name=\"s\">lib</string><style name=\"T\"><item name=\"android:text\">x</item><item name=\"android:hint\">y</item></style></resources>");
    d.file("app/res/values/v.xml", "<resources><string name=\"s\">app</string><style name=\"T\"><item name=\"android:text\">z</item></style></resources>");
    d.file("app/res/layout/main.xml", "<View xmlns:android=\"http://schemas.android.com/apk/res/android\" android:id=\"@+id/root\" android:layout_width=\"1dp\" android:layout_height=\"1dp\"/>");
    d.file("bad/res/values/v.xml", "<resources>\n<color name=\"c\">nonsense</color></resources>");
    let manifest = d.file("AndroidManifest.xml", "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"a.b\"><uses-sdk android:minSdkVersion=\"24\"/><application android:label=\"@string/s\"/></manifest>");

    let zip = d.join("lib.zip");
    aapt.compile_aar(&d.join("my lib/res"), &zip).unwrap();
    let job = |res: &str| list_res(&d.join(res)).unwrap().into_iter().map(|f| (f, d.join("flat out").join(res))).collect::<Vec<_>>();
    // The daemons are used again after an error, and the message names file and line.
    for _ in 0..3 {
        let e = aapt.compile_all(&job("bad/res"), false).unwrap_err().0;
        assert!(e.contains("bad/res/values/v.xml:2: error: invalid color"), "{e}");
    }
    let mut layers = vec![zip];
    layers.extend(aapt.compile_all(&job("app/res"), false).unwrap());

    let android = var("TANDOOR_ANDROID_JAR");
    let (out, r, ids) = (d.join("out.ap_"), d.join("R.txt"), d.join("ids.txt"));
    let mut link = Link {
        android_jar: &android,
        manifest: &manifest,
        layers: &layers,
        out: &out,
        r_txt: &r,
        stable_ids_out: Some(&ids),
        stable_ids_in: None,
        package: None,
        no_compress: &[],
        locales: &[],
        density: None, proto: false, keep_rules: None,
        split: None,
    };
    aapt.link(&link).unwrap();
    let names: Vec<String> = linked_resources(&out).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["AndroidManifest.xml", "res/layout/main.xml", "resources.arsc"]);
    let table = Table::read(&r).unwrap();
    let dump = std::process::Command::new(d.join("store/aapt2")).args(["dump", "resources"]).arg(&out).output().unwrap();
    let dump = String::from_utf8(dump.stdout).unwrap();
    assert!(dump.contains("() \"app\"") && !dump.contains("\"lib\""), "{dump}");
    assert!(dump.contains("() (style) size=1"), "the app's style must replace the library's as a whole: {dump}");

    // A new resource that sorts first must not move the ids of the others.
    d.file("more/res/values/v.xml", "<resources><string name=\"a\">new</string></resources>");
    let more = [layers.clone(), aapt.compile_all(&job("more/res"), false).unwrap()].concat();
    let old_ids = d.join("old.txt");
    std::fs::copy(&ids, &old_ids).unwrap();
    link.layers = &more;
    link.stable_ids_in = Some(&old_ids);
    aapt.link(&link).unwrap();
    let new = Table::read(&r).unwrap();
    assert_eq!(new.values[&Type::String]["s"], table.values[&Type::String]["s"]);
    assert_eq!(new.values[&Type::String].len(), 2);

    // An error of the link step leaves the old output and nothing temporary.
    let before = std::fs::read(&out).unwrap();
    d.file("AndroidManifest.xml", "<manifest package=\"a.b\" xmlns:android=\"http://schemas.android.com/apk/res/android\"><application android:label=\"@string/none\"/></manifest>");
    let e = aapt.link(&link).unwrap_err().0;
    assert!(e.contains("string/none") && std::fs::read(&out).unwrap() == before, "{e}");
    assert!(!std::fs::read_dir(&*d).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
    aapt.stop_idle();
    aapt.link(&Link { manifest: &d.file("m2.xml", "<manifest package=\"a.b\"/>"), ..link }).unwrap();
}

#[test]
#[ignore = "needs TANDOOR_AAPT2_JAR and TANDOOR_ANDROID_JAR"]
fn metadata_relink_matches_every_byte_of_a_full_link() {
    let d = Dir::new();
    let aapt = Aapt2::new(&unpack(&var("TANDOOR_AAPT2_JAR"), &d.join("store")).unwrap(), 1);
    d.file("res/values/v.xml", "<resources><string name=\"label\">app</string><style name=\"T\"/></resources>");
    d.file("res/layout/main.xml", "<View/>");
    d.file("res/raw/data.mp3", "uncompressed");
    d.file("over/res/values/overlay.xml", r#"<resources><string name="label">overlay</string></resources>"#);
    let layers = [d.join("res.zip"), d.join("overlay.zip")];
    aapt.compile_aar(&d.join("res"), &layers[0]).unwrap();
    aapt.compile_aar(&d.join("over/res"), &layers[1]).unwrap();
    let xml = |value: &str| format!(r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="a.b">
        <uses-sdk android:minSdkVersion="24"/>
        <application android:label="@string/label" android:theme="@style/T">
          <meta-data android:name="revision" android:value="{value}"/>
        </application></manifest>"#);
    let android = var("TANDOOR_ANDROID_JAR");
    let out = d.join("linked.ap_");
    let txt = d.join("R.txt");
    let full = d.join("full.ap_");
    let name = "AndroidManifest.xml";
    let mut previous = xml("before");
    let manifest = d.file(name, &previous);
    let link = Link {
        android_jar: &android, manifest: &manifest, layers: &layers, out: &out, r_txt: &txt,
        stable_ids_out: None, stable_ids_in: None, package: None, no_compress: &[], locales: &[],
        density: None, proto: false, keep_rules: None, split: None,
    };
    assert!(aapt.link(&link).unwrap().warnings.is_empty());
    for value in ["after", "x", "true", "53", "a_much_longer_metadata_value", "before"] {
        let current = xml(value);
        d.file(name, &current);
        assert!(aapt.relink_metadata(&link, &previous), "{value}");
        let clean = Link { out: &full, r_txt: &d.join("clean.txt"), split: None, ..link };
        assert!(aapt.link(&clean).unwrap().warnings.is_empty());
        assert!(std::fs::read(&out).unwrap() == std::fs::read(&full).unwrap(), "{value}");
        assert_eq!(std::fs::read(&txt).unwrap(), std::fs::read(clean.r_txt).unwrap());
        previous = current;
    }
    let good = std::fs::read(&out).unwrap();
    d.file(name, xml("valid"));
    assert!(!aapt.relink_metadata(&link, &xml("wrong")));
    let split = tandoor_android::aapt2::Split { base: &full, id: 0x80 };
    assert!(!aapt.relink_metadata(&Link { split: Some(split), ..link }, &previous));
    assert!(!aapt.relink_metadata(&Link { split: None, proto: true, ..link }, &previous));
    d.file(name, xml("valid").replace("@string/label", "@android:string/ok"));
    assert!(!aapt.relink_metadata(&link, &previous));
    d.file(name, xml("valid").replace("android:name=\"revision\" android:value=\"valid\"",
                                        "android:value=\"valid\" android:name=\"revision\""));
    assert!(!aapt.relink_metadata(&link, &previous));
    d.file(name, xml("@string/missing"));
    assert!(!aapt.relink_metadata(&link, &previous));
    assert!(aapt.link(&link).is_err());
    assert_eq!(std::fs::read(&out).unwrap(), good);
    assert!(!std::fs::read_dir(&*d).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
}
