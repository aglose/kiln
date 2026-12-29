//! From a small model of a Gradle project to build files and back to the same values.

use tandoor_xdl::catalog::Catalog;
use tandoor_xdl::compare::compare;
use tandoor_xdl::convert::convert;
use tandoor_xdl::project::{Evaluated, Sources};
use serde_json::{json, Value};
use std::path::Path;

const CATALOG: &str = r#"
[versions]
kotlin = "2.3.0"
[libraries]
compose-bom = { module = "androidx.compose:compose-bom", version = "2025.09.01" }
compose-preview = { module = "androidx.compose.ui:ui-tooling-preview" }
hilt-android = { module = "com.google.dagger:hilt-android", version = "2.59" }
hilt-compiler = { module = "com.google.dagger:hilt-compiler", version = "2.59" }
desugar = { module = "com.android.tools:desugar_jdk_libs", version = "2.1.4" }
truth = { module = "com.google.truth:truth", version = "1.4" }
[plugins]
kotlin = { id = "org.jetbrains.kotlin.android", version.ref = "kotlin" }
"#;

const COMPOSE: &str = "org.jetbrains.kotlin.compose.compiler.gradle.ComposeCompilerGradleSubplugin";
const HILT: &str = "dagger.hilt.android.plugin.HiltGradlePlugin";

/// A library module; `more` is on top of what all have.
fn library(path: &str, plugins: &[&str], more: &[(&str, Value)], stability: bool) -> Value {
    let dir = path[1..].replace(':', "/");
    let mut declared = json!({
        "api": [{"lib": "org.jetbrains.kotlin:kotlin-stdlib:2.3.0"}],
        "coreLibraryDesugaring": [{"lib": "com.android.tools:desugar_jdk_libs:2.1.4"}],
        "androidJdkImage": [{"files": ["/sdk/core.jar"]}],
        "implementation": [],
    });
    for (c, d) in more {
        let list = declared.as_object_mut().unwrap().entry(*c).or_insert(json!([]));
        list.as_array_mut().unwrap().push(d.clone());
    }
    if plugins.contains(&COMPOSE) && stability {
        declared["implementation"].as_array_mut().unwrap().extend([json!({"lib": "androidx.compose:compose-bom:2025.09.01", "bom": true}), json!({"lib": "androidx.compose.ui:ui-tooling-preview"})]);
    }
    if plugins.contains(&HILT) {
        declared["implementation"].as_array_mut().unwrap().push(json!({"lib": "com.google.dagger:hilt-android:2.59"}));
        declared["ksp"] = json!([{"lib": "com.google.dagger:hilt-compiler:2.59"}]);
    }
    let mut free = vec!["-opt-in=a.B", "-Xfoo"];
    if plugins.contains(&COMPOSE) {
        free.push("-Xallow-unstable-dependencies");
    }
    let options = |on: bool| if on { json!({
        "dagger.fastInit": "enabled", "dagger.hilt.android.internal.disableAndroidSuperclassValidation": "true",
        "dagger.hilt.android.internal.projectType": "LIBRARY", "dagger.hilt.internal.useAggregatingRootProcessor": "false",
    }) } else { json!({}) };
    json!({
        "path": path, "dir": dir, "kind": "androidLibrary", "plugins": plugins, "declared": declared,
        "android": {
            "namespace": format!("org.example{}", path.replace(':', ".")), "compileSdk": 37, "minSdk": 24, "buildTools": "36.0.0", "desugar": true,
            "resourcePrefix": format!("{}_", path[1..].replace(':', "_")), "features": {"compose": plugins.contains(&COMPOSE)}, "flavors": [
                {"name": "demo", "dimension": "content"}, {"name": "prod", "dimension": "content"},
            ], "buildTypes": [
                {"name": "debug", "debuggable": true, "minify": false, "coverage": false}, {"name": "release", "debuggable": false, "minify": false, "coverage": false},
            ], "packaging": {"excludes": [], "pickFirsts": [], "merges": []},
        },
        "tasks": {
            "java": {"source": "17", "target": "17"},
            "kotlin": {"free": free, "jvmTarget": "17", "optIn": [], "pluginOptions": if stability { vec![
                "other:stabilityConfigurationPath=/p/other.conf",
                "androidx.compose.compiler.plugins.kotlin:stabilityConfigurationPath=/p/stable.conf",
            ] } else { vec![] }},
            "ksp": {"options": options(plugins.contains(&HILT))},
        },
    })
}

fn model() -> Value {
    let truth = ("testImplementation", json!({"lib": "com.google.truth:truth:1.4"}));
    let data = ("implementation", json!({"module": ":core:data"}));
    let screen = ["ScreenConventionPlugin", COMPOSE, HILT];
    let mut modules = vec![
        library(":core:data", &["com.example.OddPlugin"], &[truth.clone()], false),
        // The compiler plugin without the libraries.
        library(":core:keys", &[COMPOSE], &[("prodImplementation", json!({"lib": "a:b:1", "exclude": ["c:d"]}))], false),
        library(":home", &screen, &[data.clone(), truth.clone()], true),
        library(":search", &screen, &[data.clone(), data.clone(), truth.clone()], true),
        library(":settings", &[COMPOSE, HILT], &[truth.clone()], true),
    ];
    modules.push(json!({"path": ":core", "dir": "core", "kind": "none"}));
    json!({"name": "small", "root": "/p", "variant": "demoDebug", "modules": modules})
}

#[test]
fn the_files_say_what_the_model_says() {
    let model = model();
    let done = convert(&model, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let root = file("tandoor.xdl");
    assert_eq!(root, include_str!("convert/root.xdl"), "{root}");
    assert_eq!(file("home/tandoor.xdl"), "screen {\n  namespace \"org.example.home\"\n}\n");
    assert_eq!(
        file("core/keys/tandoor.xdl"),
        "androidLibrary {\n  namespace \"org.example.core.keys\"\n  flavors { put [prod: { dependencies { implementation [{ library \"a:b:1\", exclude [\"c:d\"] }] } }] }\n\n  compose { stabilityFiles { remove [\"stable.conf\"] }, addLibraries false }\n}\n"
    );
    assert_eq!(done.notes, [
        ":core:data: Tandoor has no word for the plugin OddPlugin",
        ":search: :projects.core.data is twice in implementation; once is enough",
        "the version of ksp is not in the catalog; write it in `tools`",
    ]);

    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), root.into(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let lines = compare(&model, &p);
    let unexplained: Vec<_> = lines.iter().filter(|l| !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging")).collect();
    assert!(lines.len() > 100 && unexplained.is_empty(), "{unexplained:#?}");

    // What is wrong is found.
    let mut other = model.clone();
    other["modules"][2]["android"]["minSdk"] = json!(26);
    other["modules"][3]["declared"]["api"].as_array_mut().unwrap().push(json!({"lib": "x:y:1"}));
    let more: Vec<_> = compare(&other, &p).into_iter().filter(|l| !lines.contains(l)).map(|l| (l.module, l.what, l.gradle, l.tandoor)).collect();
    let text = |t: &str| Some(t.to_string());
    assert_eq!(more, [(":home".into(), "minSdk".into(), text("26"), text("24")), (":search".into(), "dependency".into(), text("api: x:y:1"), None)]);
}

#[test]
fn order_constants_and_rules() {
    let mut m = model();
    // Hilt stands in the middle of what the module names itself.
    let home = &mut m["modules"][4];
    home["declared"]["implementation"] = json!([{"lib": "a:first:1"}, {"lib": "com.google.dagger:hilt-android:2.59"}, {"module": ":core:data"}, {"lib": "androidx.compose:compose-bom:2025.09.01", "bom": true}, {"lib": "androidx.compose.ui:ui-tooling-preview"}]);
    home["android"]["features"]["buildConfig"] = json!(true);
    home["android"]["constants"] = json!({"SHOWN": {"type": "String", "value": "\"x\"", "from": null}, "BIG": {"type": "long", "value": "3L", "from": null}});
    // No value: it stands in no build file, so it may be a secret.
    home["android"]["constantsInEffect"] = json!({"DEBUG": {"type": "boolean", "value": "true"}, "KEY": {"type": "String", "value": null, "from": null}, "URL": {"type": "String", "value": "\"http://x\"", "from": "local"}});
    m["rules"] = json!({"a:b": {"to": "a:b:1", "forced": true}, "c:d": {"to": "e:f:2", "forced": false}, "e:f": {"to": "e:f:2", "forced": false}, "g:h": {"to": ":core:data", "forced": false}});
    m["versions"] = json!({});
    m["rules"]["local:bridge"] = json!({"to":"local:android:1", "scoped":true});
    m["modules"][4]["replacements"] = json!({"local:bridge":"local:android:1"});
    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let root = file("tandoor.xdl");
    assert!(root.contains("force [\"a:b:1\"]") && root.contains("replace [\"c:d\": \"e:f:2\", \"g:h\": :projects.core.data]"), "{root}");
    let home = file("settings/tandoor.xdl");
    for line in ["KEY: { localProperty \"KEY\" }", "URL: { localProperty \"URL\", otherwise \"http://x\" }", "SHOWN: \"x\"", "BIG: { type \"long\", value \"3L\" }"] {
        assert!(home.contains(line), "{line}\n{home}");
    }
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), root.into(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    assert_eq!(p.replace.len(), 2);
    assert!(p.module(":core:data").unwrap().replace.is_empty());
    let local = p.module(":settings").unwrap();
    assert_eq!(local.replace[0].0, ("local".into(), "bridge".into()));
    assert_eq!(local.unit_tests().replace, local.replace);
    let order: Vec<String> = p.module(":settings").unwrap().dependencies.iter().filter(|d| d.configuration() == "implementation").map(|d| format!("{:?}", d.on)).collect();
    let at = |what: &str| order.iter().position(|d| d.contains(what)).unwrap_or_else(|| panic!("{what}: {order:#?}"));
    assert!(at("first") < at("hilt-android") && at("hilt-android") < at(":core:data") && at(":core:data") < at("compose-bom"), "{order:#?}\n{home}");
}

/// What large apps have besides: classes for layouts, parcels, Metro, placeholders, C++ and folders in odd places.
#[test]
fn features_of_large_apps() {
    let mut m = model();
    let x = &mut m["modules"][0];
    x["plugins"] = json!(["org.jetbrains.kotlin.gradle.internal.ParcelizeSubplugin", "dev.zacsweers.metro.gradle.MetroGradleSubplugin"]);
    let runtime = json!([{"lib": "dev.zacsweers.metro:runtime:1.6.0"}]);
    for c in ["debugImplementation", "debugUnitTestImplementation", "debugAndroidTestImplementation"] {
        x["declared"][c] = runtime.clone();
    }
    x["declared"]["api"].as_array_mut().unwrap().push(json!({"lib": "androidx.databinding:viewbinding:9.5.3"}));
    x["declared"]["lintChecks"] = json!([{"module": ":home"}]);
    x["declared"]["androidTestUtil"] = json!([{"lib": "androidx.test:orchestrator:1.5", "transitive":false, "unsupportedArtifacts":true}]);
    x["android"]["features"] = json!({"viewBinding": true});
    x["android"]["placeholders"] = json!({"icon": {"type": "String", "value": "\"@mipmap/a\"", "from": null}, "key": {"type": "String", "value": null, "from": null}});
    x["android"]["sourceSets"] = json!({"main": {"java": ["/p/core/data/src/main/java"], "kotlin": ["/p/core/data/src/main/java", "/p/core/data/src/more"], "resources": ["/p/core/data/src/main/resources", "/p/scripts"], "assets": ["/p/core/data/build/made"]}});
    x["effective"] = json!({"native": ["/p/core/data/cpp/CMakeLists.txt"], "cmake": {"ndk": "30.0.1", "version": "3.22.1", "arguments": ["-DA=1"], "cFlags": [], "cppFlags": ["-O2"], "targets": [], "abiFilters": ["x86"]}});
    let k = &mut x["tasks"]["kotlin"];
    k["pluginOptions"] = json!(["dev.zacsweers.metro.compiler:enabled=true", "dev.zacsweers.metro.compiler:debug=false", "dev.zacsweers.metro.compiler:interop-include-javax-annotations=true"]);
    k["free"].as_array_mut().unwrap().extend(tandoor_xdl::project::Metro::order().map(Value::from));
    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let text = file("core/data/tandoor.xdl");
    for part in ["parcelize {}", "viewBinding { version \"9.5.3\" }", "metro { version \"1.6.0\", options [\"interop-include-javax-annotations\": \"true\"] }", "key: { localProperty \"key\" }", "\"../../scripts\"", "\"src/more\"", "cmake \"cpp/CMakeLists.txt\"", "abis [\"x86\"]", "checks [:projects.home]", "orchestrator"] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert!(!text.contains("build/made") && !text.contains("debug=") && !text.contains("metro:runtime") && !text.contains("compiler-plugin-order"), "{text}");
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), file("tandoor.xdl").into(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let odd: Vec<_> = compare(&m, &p).into_iter().filter(|l| l.module == ":core:data" && !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging")).collect();
    assert!(odd.is_empty(), "{odd:#?}\n{text}");
    // Options said by the module win over the usual ones, and each is told once.
    let d = p.module(":core:data").unwrap();
    assert_eq!(d.features.metro.as_ref().unwrap().told().count(), 5);
    let c = d.features.native_code.as_ref().unwrap();
    assert_eq!((c.ndk.as_str(), c.cmake_version.as_str(), &c.cpp_flags[..]), ("30.0.1", "3.22.1", &["-O2".to_string()][..]));
}

/// The other way to build C and C++, and the libraries for it that come in AARs.
#[test]
fn ndk_build_and_prefab() {
    let mut m = model();
    let x = &mut m["modules"][0];
    x["android"]["features"] = json!({"prefab": true, "prefabPublishing": true});
    x["android"]["prefabPackage"] = json!({"name": "data", "version": "1.2-SNAPSHOT", "modules": [
        {"name": "data-one", "headers": "/p/core/data/src/main/jni/include", "libraryName": "libone", "headerOnly": false},
        {"name": "head", "headers": "/p/shared/include", "libraryName": null, "headerOnly": true}]});
    x["effective"] = json!({"native": ["/p/core/data/src/main/jni/Android.mk"], "cmake": null, "ndkBuild": {"ndk": "30.0.1", "arguments": ["APP_STL=c++_shared", "-j2"], "cFlags": ["-DC=1"], "cppFlags": ["-O2"], "targets": ["one"], "abiFilters": ["x86"]},
        "abiFilters": ["x86_64", "x86"], "nativeOptions": {"prefab.data-one.exportLibraries": ["-llog", ":head"]}});
    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    assert!(!done.notes.iter().any(|n| format!("{n:?}").contains("refab")), "{:?}", done.notes);
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let text = file("core/data/tandoor.xdl");
    assert!(text.contains("prefab {}") && text.contains("ndkBuild \"src/main/jni/Android.mk\"") && !text.contains("cmake"), "{text}");
    let load = |text: &str| {
        let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), if f == "core/data/tandoor.xdl" { text.to_string() } else { t.clone() })).collect();
        let s = Sources::parse(Path::new("."), file("tandoor.xdl").into(), Some(CATALOG), files).unwrap();
        Evaluated::new(&s).project().map_err(|e| e[0].to_string())
    };
    let p = load(text).unwrap();
    let f = &p.module(":core:data").unwrap().features;
    let c = f.native_code.as_ref().unwrap();
    assert!(f.prefab && c.ndk_build.as_deref() == Some("src/main/jni/Android.mk") && c.ndk == "30.0.1");
    assert_eq!([&c.arguments, &c.c_flags, &c.cpp_flags, &c.targets, &c.abis].map(|l| l.join(" ")), ["APP_STL=c++_shared -j2", "-DC=1", "-O2", "one", "x86 x86_64"]);
    let mine = &p.module(":core:data").unwrap().android.as_ref().unwrap().prefab_publishing;
    assert_eq!(mine.iter().map(|m| (m.name.as_str(), m.headers.as_deref().unwrap(), m.library_name.as_deref(), m.header_only, m.export_libraries.join(" "))).collect::<Vec<_>>(),
        [("data-one", "src/main/jni/include", Some("libone"), false, "-llog :head".to_string()), ("head", "../../shared/include", None, true, String::new())]);
    assert_eq!(p.publishing(":core:data").unwrap().version.as_deref(), Some("1.2-SNAPSHOT"));
    for (old, new, word) in [("\":head\"", "\":haed\"", "did you mean"), ("\"libone\"", "\"lib/one\"", "not a name that Prefab can use")] {
        let e = load(&text.replace(old, new)).unwrap_err();
        assert!(e.contains(word), "{e}\n{text}");
    }
    // Gradle refuses two as well.
    let e = load(&text.replace("ndkBuild", "cmake \"CMakeLists.txt\", ndkBuild")).unwrap_err();
    assert!(e.contains("CMake or with ndk-build"), "{e}");
}

#[test]
fn declarative_generated_assets_round_trip() {
    let mut m = model();
    m["modules"][0]["generatedAssets"] = json!([
        {"name": "copyConfigPatches", "dest": "/p/core/data/build/generated/assets/configPatches", "from": ["/p/core/data/patches/second.json", "/p/core/data/patches/first.json"], "into": "", "include": ["**/*.json"], "exclude": ["**/draft/**"], "flatten": false},
        {"name": "emptyCopy", "dest": "/p/core/data/build/generated/assets/empty", "from": [], "into": "", "include": [], "exclude": [], "flatten": false},
        {"name": "listed", "dest": "/p/core/data/build/generated/assets/listed", "from": ["/private/place/a.json"], "into": "", "include": [], "exclude": [], "flatten": false, "fromProperty": "items.list"}
    ]);
    m["modules"][0]["android"]["features"]["buildConfig"] = json!(true);
    m["modules"][0]["android"]["constants"]["LISTED"] = json!({"type": "String", "value": null, "from": null, "assetNames": "listed"});
    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let text = file("core/data/tandoor.xdl");
    assert!(text.contains("copyConfigPatches:") && text.contains("\"patches/second.json\"") && text.contains("emptyCopy: { from [] }"), "{text}");
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), file("tandoor.xdl").into(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let a = p.module(":core:data").unwrap().android.as_ref().unwrap();
    let v = p.module(":core:data").unwrap().variants().into_iter().next().unwrap();
    let rules = a.generated_assets_for(&v);
    assert_eq!(rules.len(), 3);
    assert_eq!(rules["listed"].from_property.as_deref(), Some("items.list"));
    assert!(text.contains("LISTED: { assetNames \"listed\" }") && !text.contains("/private/place"), "{text}");
    assert_eq!(rules["copyConfigPatches"].include, ["**/*.json"]);
    assert_eq!(rules["copyConfigPatches"].exclude, ["**/draft/**"]);
    assert!(rules["emptyCopy"].from.is_empty());
}

#[test]
fn variant_inputs_survive_import() {
    use tandoor_xdl::project::KeepRules;
    let mut data = model();
    let app = &mut data["modules"][0];
    app["kind"] = json!("androidApplication");
    app["agp"] = json!("9.5.3");
    app["tasks"]["kotlin"]["moduleName"] = json!("sample:core:data");
    app["testRun"] = json!({"platform":true,"forkEvery":100,"includeClasses":["**/*.class"],"excludeClasses":["ui/*.class","**/screenshot/**"]});
    app["separateTestKsp"] = json!(true);
    app["testEnvironments"] = json!({"com.example:multi":"standard-jvm"});
    app["declared"]["ksp"] = json!([{"lib":"com.example:main-processor:1"}]);
    app["declared"]["kspTest"] = json!([{"lib":"com.example:test-processor:1"}]);
    app["declared"]["androidTestUtil"] = json!([{"files":["/p/core/data/local one.apk", "/p/shared/two.apk"]}]);
    app["android"]["lint"] = json!({"baseline":"../baseline.xml","release":true,"xml":true,"warningsAsErrors":true});
    app["declared"]["demoReleaseImplementation"] = json!([{"lib":"com.example:demo:1"}]);
    app["declared"]["compileOnlyApi"] = json!([{"lib":"com.example:headers:1"}]);
    app["declared"]["implementation"] = json!([{"lib":"com.example:standalone:1", "transitive":false, "artifactType":"aar", "classifier":"debug"}]);
    let a = &mut app["android"];
    a["resourcePrefix"] = Value::Null;
    a["applicationId"] = json!("org.example.app");
    a["versionCode"] = json!(1);
    a["resourceValues"] = json!({"string/title":"base", "integer/count":"12"});
    a["flavors"][0]["resourceValues"] = json!({"string/title":"demo"});
    a["buildTypes"][1]["resourceValues"] = json!({"string/title":"release"});
    a["keep"] = json!(["/p/shared/common.pro"]);
    a["buildTypes"][1]["unsigned"] = json!(true);
    a["flavors"][0]["applicationId"] = json!("demo.sample");
    a["flavors"][0]["versionCode"] = json!(17);
    a["flavors"][0]["versionName"] = json!("2.0");
    a["tests"] = json!({"testNamespace":"sample.tests", "testApplicationId":"demo.base.test",
        "runner":"sample.Base", "runnerArguments":{"flag":"default","common":"yes"}});
    a["flavors"][0]["testApplicationId"] = json!("demo.custom.test");
    a["flavors"][0]["testRunner"] = json!("sample.Custom");
    a["flavors"][0]["runnerArguments"] = json!({"flag":"custom"});
    a["flavors"][0]["targetSdk"] = json!(35);
    a["flavors"][0]["signing"] = json!("debug");
    a["packaging"]["ndk"] = json!("29.0.14206865");
    a["packaging"]["keepDebugSymbols"] = json!(["**/libkeep.so"]);
    a["buildTypes"][1]["debugSymbolLevel"] = json!("FULL");
    a["packaging"]["noCompress"] = json!([".dat"]);
    a["packaging"]["abiFilters"] = json!(["arm64-v8a"]);
    a["flavors"][0]["abiFilters"] = json!(["arm64-v8a", "x86_64"]);
    a["buildTypes"][1]["abiFilters"] = json!(["x86"]);
    a["packaging"]["locales"] = json!(["fr"]);
    a["flavors"][0]["keep"] = json!(["/p/core/data/demo.pro"]);
    a["flavors"][0]["placeholders"] = json!({"host":{"value":"\"demo.example\""}});
    a["placeholders"] = json!({"host":{"value":"\"common.example\""}});
    a["buildTypes"][1]["keep"] = json!(["/p/core/data/user.pro"]);
    a["packaging"]["jniExcludes"] = json!(["**/libunwanted.so"]);
    a["packaging"]["jniPickFirsts"] = json!(["**/libc++_shared.so"]);
    let lib = &mut data["modules"][1]["android"];
    lib["consumerKeep"] = json!(["/p/core/keys/base.pro"]);
    lib["flavors"][0]["consumerKeep"] = json!(["/p/core/keys/demo.pro"]);
    lib["buildTypes"][1]["consumerKeep"] = json!(["/p/core/keys/user.pro"]);
    let done = convert(&data, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let app = p.module(":core:data").unwrap();
    assert_eq!(p.android_plugin.version(), "9.5.3");
    assert!(p.android_builder.is_none());
    assert_eq!(app.kotlin.module_name.as_deref(), Some("sample:core:data"));
    assert!(app.testing.junit_platform);
    assert_eq!(app.testing.include_classes, ["**/*.class"]);
    assert_eq!(app.testing.exclude_classes, ["ui/*.class", "**/screenshot/**"]);
    assert!(app.testing.separate_ksp);
    use tandoor_xdl::project::On;
    assert_eq!(app.testing.helpers, [On::File("local one.apk".into()), On::File("../../shared/two.apk".into())]);
    assert!(compare(&data, &p).iter().filter(|line| line.gradle.iter().chain(&line.tandoor)
        .any(|v| v.starts_with("androidTestUtil:"))).all(|line| line.same()));
    assert_eq!(app.testing.jvm_environments, [("com.example:multi".into(), "standard-jvm".into())]);
    let processors = |m: &tandoor_xdl::project::Module| m.unit_tests().dependencies.iter()
        .map(|d| d.configuration()).filter(|n| n.starts_with("ksp")).collect::<Vec<_>>();
    assert_eq!(processors(app), ["kspTest"]);
    let mut shared = app.clone();
    shared.testing.separate_ksp = false;
    assert_eq!(processors(&shared).len(), 2);
    assert_eq!(app.testing.fork_every, 100);
    assert_eq!(app.lint.baseline.as_deref(), Some("../baseline.xml"));
    assert!(app.lint.check_release_builds && app.lint.xml_report && app.lint.warnings_as_errors);
    let artifact = app.dependencies.iter().find(|d| !d.transitive).unwrap().artifact.as_ref().unwrap();
    assert_eq!(artifact.extension, "aar");
    assert_eq!(artifact.classifier.as_deref(), Some("debug"));
    let a = app.android.as_ref().unwrap();
    assert_eq!(a.packaging.ndk.as_deref(), Some("29.0.14206865"));
    assert_eq!(a.packaging.keep_debug_symbols, ["**/libkeep.so"]);
    assert_eq!(a.build_types.iter().find(|b| b.name == "release").unwrap().debug_symbol_level.as_deref(), Some("FULL"));
    assert_eq!(a.packaging.no_compress, [".dat"]);
    assert_eq!(a.packaging.abi_filters, ["arm64-v8a"]);
    assert_eq!(a.packaging.locales, ["fr"]);
    for variant in app.variants() {
        let demo = variant.flavors == ["demo"];
        let test = a.device_for(&variant, &app.testing);
        assert_eq!(test.test_namespace.as_deref(), Some("sample.tests"));
        assert_eq!(test.test_id.as_deref(), Some(if demo { "demo.custom.test" } else { "demo.base.test" }));
        assert_eq!(test.runner.as_deref(), Some(if demo { "sample.Custom" } else { "sample.Base" }));
        let args: std::collections::BTreeMap<_,_> = test.runner_arguments.iter()
            .map(|(k, v)| (k.as_str(), p.outside.text(v).unwrap())).collect();
        assert_eq!(args["common"], "yes");
        assert_eq!(args["flag"], if demo { "custom" } else { "default" });
        let mut abis = vec!["arm64-v8a"];
        if variant.build_type == "release" { abis.push("x86"); }
        if demo { abis.push("x86_64"); }
        assert_eq!(a.abis_for(&variant), abis);
        let values = a.res_values_for(&variant);
        let expected = if variant.build_type == "release" { "release" } else if demo { "demo" } else { "base" };
        assert_eq!(p.outside.text(values["string/title"]).unwrap(), expected);
        assert_eq!(p.outside.text(values["integer/count"]).unwrap(), "12");
        let identity = a.identity(&variant, &p.outside).unwrap();
        assert_eq!(identity.0, if demo { "demo.sample" } else { "org.example.app" });
        assert_eq!(identity.1, Some(if demo { 17 } else { 1 }));
        assert_eq!(a.signing_for(&variant).is_none(), variant.name == "prodRelease");
        let deps = app.dependencies_in(tandoor_xdl::project::Scope::Main, &variant).map(|d| d.configuration()).collect::<Vec<_>>();
        assert_eq!(deps.iter().any(|c| c == "demoReleaseImplementation"), variant.name == "demoRelease");
        assert!(deps.iter().any(|c| c == "compileOnlyApi"));
    }
    assert_eq!(a.packaging.native_excludes, ["**/libunwanted.so"]);
    assert_eq!(a.packaging.native_pick_first, ["**/libc++_shared.so"]);
    assert_eq!(p.outside.text(&a.flavors[0].placeholders[0].1).unwrap(), "demo.example");
    let lib = p.module(":core:keys").unwrap().android.as_ref().unwrap();
    for v in app.variants() {
        assert_eq!(p.outside.text(a.placeholders_for(&v)["host"]).unwrap(), if v.flavors == ["demo"] { "demo.example" } else { "common.example" });
        let mut want = vec![KeepRules::File("../../shared/common.pro".into())];
        let mut consumer = vec!["base.pro"];
        if v.flavors == ["demo"] { want.push(KeepRules::File("demo.pro".into())); consumer.push("demo.pro"); }
        if v.build_type == "release" { want.push(KeepRules::File("user.pro".into())); consumer.push("user.pro"); }
        assert_eq!(a.rules_for(&v).cloned().collect::<Vec<_>>(), want);
        assert_eq!(lib.consumer_rules_for(&v).cloned().collect::<Vec<_>>(), consumer);
    }
}

#[test]
fn repositories_preserve_content_filters_and_exact_module_directories() {
    let mut m = model();
    m["repositories"] = json!([
        {"url":"https://repo.maven.apache.org/maven2/", "except":["a:b:*-nightly"]},
        {"url":"https://repo.example", "only":["a:b:1-nightly"], "moduleDirectory":"sdk-[revision]"},
        {"url":"https://repo.other", "only":["a:c:2"], "moduleDirectory":"[module]/v[revision]"},
        {"url":"https://repo.group", "only":["a.b:c:2"], "moduleDirectory":"[organisation]/[module]/[revision]"},
        {"url":"https://repo.path", "only":["a.b:c:3"], "moduleDirectory":"[organisationPath]/[module]/[revision]"}
    ]);
    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let r = Evaluated::new(&s).project().unwrap().repositories;
    assert_eq!(r[0].except, ["a:b:*-nightly"]);
    assert_eq!(r[1].only, ["a:b:1-nightly"]);
    assert_eq!(r[1].module_directory.as_deref(), Some("sdk-[revision]"));
    assert!(r[1].exclusive);
    assert_eq!(r[2].module_directory.as_deref(), Some("[module]/v[revision]"));
    assert!(r[2].exclusive);
    assert_eq!(r[3].module_directory.as_deref(), Some("[organisation]/[module]/[revision]"));
    assert_eq!(r[4].module_directory.as_deref(), Some("[organisationPath]/[module]/[revision]"));
}

#[test]
fn project_debug_key_and_git_providers_survive_conversion() {
    use tandoor_xdl::project::{ConstantValue, GitField};
    let mut data = model();
    let app = &mut data["modules"][0];
    app["kind"] = json!("androidApplication");
    let a = &mut app["android"];
    a["resourcePrefix"] = Value::Null;
    a["applicationId"] = json!("org.example.app");
    a["keys"] = json!({"debug":"/p/keys/team store.jks", "upload":"/p/keys/release.jks"});
    a["standardDebugCredentials"] = json!(true);
    a["buildTypes"][0]["signing"] = json!("debug");
    a["buildTypes"][1]["unsigned"] = json!(true);
    a["flavors"][0]["signing"] = json!("upload");
    a["features"]["buildConfig"] = json!(true);
    a["constantsInEffect"] = json!({
        "REF":{"type":"String", "git":"branch"},
        "SHA":{"type":"String", "git":"revision", "short":8},
        "FULL":{"type":"String", "git":"revision"},
        "GIT_REVISION":{"type":"String", "value":null},
        "OTHER":{"type":"String", "git":"revision", "short":-1},
        "LOCAL":{"type":"String", "git":"branch", "from":"local"},
    });
    let convert_app = |data: &Value| convert(data, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let done = convert_app(&data);
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap();
    let app = p.module(":core:data").unwrap();
    let a = app.android.as_ref().unwrap();
    assert_eq!(a.debug_keystore.as_deref(), Some("../../keys/team store.jks"));
    for v in app.variants() {
        assert_eq!(a.signing_for(&v), match v.name.as_str() {
            "demoRelease" => Some("upload"), "prodRelease" => None, _ => Some("debug"),
        });
    }
    let field = |n| &a.build_config.as_ref().unwrap().iter().find(|c| c.name == n).unwrap().value;
    assert_eq!(field("REF"), &ConstantValue::Git(GitField::Branch));
    assert_eq!(field("SHA"), &ConstantValue::Git(GitField::Revision(Some(8))));
    assert_eq!(field("FULL"), &ConstantValue::Git(GitField::Revision(None)));
    for n in ["GIT_REVISION", "OTHER", "LOCAL"] {
        assert!(matches!(field(n), ConstantValue::Plain(tandoor_xdl::outside::Given::From(_))));
    }
    for (credentials, path) in [(json!(false), "/p/key"), (Value::Null, "/p/key"),
        (json!(true), "/private/key"), (json!(true), "/p/../outside")] {
        data["modules"][0]["android"]["standardDebugCredentials"] = credentials;
        data["modules"][0]["android"]["keys"]["debug"] = json!(path);
        assert!(convert_app(&data).files.iter().all(|(_, t)| !t.contains("debugKeystore")));
    }

    // A standalone androidTest module with a named alias for the standard Android debug keystore
    // (such as DuckDuckGo's :macrobenchmark `debugKey`) collapses to `:debug` without inventing
    // env-var signing credentials, while non-standard aliases stay explicit.
    let mut bench = model();
    bench["modules"][0]["kind"] = json!("androidApplication");
    bench["modules"][0]["android"]["applicationId"] = json!("org.example.app");
    bench["modules"][0]["android"]["resourcePrefix"] = Value::Null;
    let m = &mut bench["modules"][2];
    m["kind"] = json!("androidTest");
    let ba = &mut m["android"];
    ba["resourcePrefix"] = Value::Null;
    ba["targetProjectPath"] = json!(":core:data");
    ba["selfInstrumenting"] = json!(true);
    ba["flavors"] = json!([]);
    ba["missing"] = json!({"content": ["demo"]});
    ba["keys"] = json!({"debug": "/home/user/.android/debug.keystore", "debugKey": "/home/user/.android/debug.keystore", "custom": "/home/user/custom.jks"});
    ba["standardDebugCredentials"] = json!(true);
    ba["standardDebugAliases"] = json!(["debugKey"]);
    ba["buildTypes"] = json!([
        {"name": "debug", "debuggable": true, "signing": "debug"},
        {"name": "release", "debuggable": false, "signing": "debugKey"}
    ]);
    let done = convert_app(&bench);
    let xdl = &done.files.iter().find(|(f, _)| f == "home/tandoor.xdl").unwrap().1;
    assert!(xdl.contains("signing :debug"), "{xdl}");
    assert!(!xdl.contains("debugKey") && !xdl.contains("DEBUGKEY_"), "{xdl}");
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap();
    let bm = p.module(":home").unwrap();
    let rel = bm.variants().into_iter().find(|v| v.name == "release").unwrap();
    assert_eq!(bm.android.as_ref().unwrap().signing_for(&rel), Some("debug"));
    assert!(bm.android.as_ref().unwrap().signing.is_empty());

    // Without standardDebugCredentials=true, debugKey must NOT collapse to :debug.
    bench["modules"][2]["android"]["standardDebugCredentials"] = json!(false);
    let strict = convert_app(&bench);
    let strict_xdl = &strict.files.iter().find(|(f, _)| f == "home/tandoor.xdl").unwrap().1;
    assert!(strict_xdl.contains("DEBUGKEY_KEY_ALIAS"), "{strict_xdl}");
}

#[test]
fn only_a_matching_external_signing_store_becomes_portable() {
    use tandoor_xdl::convert::convert_with_store_files;
    use tandoor_xdl::outside::{Given, SourceKind};

    let catalog = Catalog::parse("libs", CATALOG).unwrap();
    let signed = |file: &str| {
        let mut data = model();
        data["variant"] = json!("demoRelease");
        let app = &mut data["modules"][0];
        app["kind"] = json!("androidApplication");
        app["variant"] = json!("demoRelease");
        app["android"]["resourcePrefix"] = Value::Null;
        app["android"]["applicationId"] = json!("org.example.app");
        app["android"]["buildTypes"][1]["signing"] = json!("release");
        app["android"]["keys"] = json!({"release": file});
        app["effective"] = json!({"buildType": "release", "signing": {"file": file}});
        data
    };

    let external = "/p-fixtures/team store.jks";
    let data = signed(external);
    let lookup = |name: &str| {
        assert_eq!(name, "RELEASE_STORE_FILE");
        Some(external.to_owned())
    };
    let done = convert_with_store_files(&data, &catalog, &lookup).unwrap();
    assert!(done.files.iter().all(|(_, text)| !text.contains(external)));
    assert!(done.files.iter().any(|(_, text)| text.contains(r#"storeFile { env "RELEASE_STORE_FILE" }"#)));
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let sources = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let project = Evaluated::new(&sources).project().unwrap();
    let android = project.module(":core:data").unwrap().android.as_ref().unwrap();
    let release = android.signing.iter().find(|key| key.name == "release").unwrap();
    let Given::From(source) = &release.store_file else { panic!("expected a deferred store path") };
    assert_eq!(source.kind, SourceKind::Environment);
    assert_eq!(source.name, "RELEASE_STORE_FILE");
    assert_eq!(source.otherwise, None);

    // Preserve literal paths unless the environment, declared key and
    // selected variant agree. A shared prefix alone does not imply ancestry.
    let unchanged = |model: &Value, lookup: &dyn Fn(&str) -> Option<String>| {
        let result = convert_with_store_files(model, &catalog, lookup).unwrap();
        let original = convert(model, &catalog).unwrap();
        assert_eq!(result.files, original.files);
        assert_eq!(result.notes, original.notes);
    };
    unchanged(&data, &|_| None);
    unchanged(&data, &|_| Some("/other/team store.jks".into()));
    let forbidden = |_: &str| -> Option<String> { panic!("unexpected signing store lookup") };
    let mut shared = data.clone();
    shared["modules"][0]["android"]["keys"]["upload"] = json!(external);
    unchanged(&shared, &forbidden);
    for root in ["p", "/p/.", "/p/../p", "/p//project"] {
        let mut other = data.clone();
        other["root"] = json!(root);
        unchanged(&other, &forbidden);
    }
    for file in ["keys/release.jks", "/p/keys/release.jks", "/other/../fixture.ks", "/other/./fixture.ks", "/other//fixture.ks"] {
        unchanged(&signed(file), &forbidden);
    }
    for effective in [json!({}), json!({"file":"/other/team store.jks"})] {
        let mut other = data.clone();
        other["modules"][0]["effective"]["signing"] = effective;
        unchanged(&other, &forbidden);
    }
    let mut debug = signed(external);
    debug["variant"] = json!("demoDebug");
    let app = &mut debug["modules"][0];
    app["variant"] = json!("demoDebug");
    app["effective"]["buildType"] = json!("debug");
    app["android"]["keys"] = json!({"debug": external});
    app["android"]["standardDebugCredentials"] = json!(true);
    app["android"]["buildTypes"][0]["signing"] = json!("debug");
    app["android"]["buildTypes"][1]["signing"] = Value::Null;
    unchanged(&debug, &forbidden);
}

#[test]
fn test_fixtures_and_junit_filters_survive_import() {
    use tandoor_xdl::project::{Bucket, On, Scope};
    let mut m = model();
    // :core:data enables Android testFixtures with androidResources and its own fixture deps
    let data = &mut m["modules"][0];
    data["testFixtures"] = json!(true);
    data["testFixturesResources"] = json!(true);
    data["declared"]["testFixturesApi"] = json!([
        {"module": ":core:data"}, // Gradle's implicit self-dep
        {"lib": "com.example:fixture-api:1.0"}
    ]);
    data["declared"]["testFixturesImplementation"] = json!([{"lib": "com.example:fixture-impl:1.0"}]);
    data["declared"]["testImplementation"].as_array_mut().unwrap().push(json!({"module": ":core:data", "testFixtures": true}));
    data["testRun"] = json!({
        "platform": true,
        "includeTests": ["*Fast*", "com.example.Unit*"],
        "excludeTests": ["*Flaky*"],
        "includeTags": ["fast", "smoke"],
        "excludeTags": ["slow"],
    });
    // :home consumes testFixtures(:core:data) and an external library's testFixtures, with JUnit 4 categories
    let home = &mut m["modules"][2];
    home["declared"]["testImplementation"].as_array_mut().unwrap().extend([
        json!({"module": ":core:data", "testFixtures": true}),
        json!({"lib": "com.example:ext:2.0", "testFixtures": true, "exclude": ["org.hamcrest"]}),
    ]);
    home["testRun"] = json!({
        "platform": false,
        "includeTests": ["HomeTest.*"],
        "excludeTests": ["HomeTest.ignored"],
        "includeCategories": ["com.example.Fast"],
        "excludeCategories": ["com.example.Slow"],
    });
    // Add a JVM module with java-test-fixtures plugin
    m["modules"].as_array_mut().unwrap().push(json!({
        "path": ":jvm-fixtures", "dir": "jvm-fixtures", "kind": "jvmLibrary",
        "plugins": ["org.gradle.api.plugins.JavaLibraryPlugin", "org.gradle.api.plugins.JavaTestFixturesPlugin"],
        "testFixtures": true,
        "declared": {
            "api": [{"lib": "org.jetbrains.kotlin:kotlin-stdlib:2.3.0"}],
            "testFixturesApi": [{"module": ":jvm-fixtures"}, {"lib": "com.example:jvm-api:1.0"}],
            "testFixturesImplementation": [{"lib": "com.example:jvm-impl:1.0"}],
            "testImplementation": [{"module": ":jvm-fixtures", "testFixtures": true}],
        },
        "sourceSets": {"main": {}, "testFixtures": {}},
        "tasks": {"java": {"source": "17", "target": "17"}, "kotlin": {"free": [], "jvmTarget": "17", "optIn": [], "pluginOptions": []}},
    }));

    assert!(tandoor_xdl::convert::unknown_plugins(&m["modules"][m["modules"].as_array().unwrap().len() - 1]).is_empty());

    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));

    let lines = compare(&m, &p);
    let unexplained: Vec<_> = lines.iter().filter(|l| !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging")).collect();
    assert!(unexplained.is_empty(), "{unexplained:#?}");

    let data = p.module(":core:data").unwrap();
    let tf_cfg = data.testing.fixtures.as_ref().unwrap();
    assert!(tf_cfg.enabled && tf_cfg.android_resources);
    assert_eq!(data.testing.include_tests, ["*Fast*", "com.example.Unit*"]);
    assert_eq!(data.testing.exclude_tests, ["*Flaky*"]);
    assert_eq!(data.testing.include_tags, ["fast", "smoke"]);
    assert_eq!(data.testing.exclude_tags, ["slow"]);
    let tf_mod = data.test_fixtures();
    assert_eq!(tf_mod.path, ":core:data@testFixtures");
    assert_eq!(tf_mod.fixtures_of.as_deref(), Some(":core:data"));
    assert_eq!(tf_mod.android.as_ref().unwrap().namespace, "org.example.core.data.testFixtures");
    assert_eq!(tf_mod.dependencies.len(), 2);
    assert!(tf_mod.dependencies.iter().any(|d| d.scope == Scope::Fixtures && d.bucket == Bucket::Api));
    assert!(tf_mod.dependencies.iter().any(|d| d.scope == Scope::Fixtures && d.bucket == Bucket::Implementation));
    // Scope::Fixtures deps must not leak directly onto unit_tests()
    assert!(data.unit_tests().dependencies.iter().all(|d| d.scope != Scope::Fixtures));

    let home = p.module(":home").unwrap();
    assert_eq!(home.testing.include_tests, ["HomeTest.*"]);
    assert_eq!(home.testing.exclude_tests, ["HomeTest.ignored"]);
    assert_eq!(home.testing.include_categories, ["com.example.Fast"]);
    assert_eq!(home.testing.exclude_categories, ["com.example.Slow"]);
    assert!(home.dependencies.iter().any(|d| d.scope == Scope::Unit && d.test_fixtures && matches!(&d.on, On::Module(m) if m == ":core:data")));
    assert!(home.dependencies.iter().any(|d| d.scope == Scope::Unit && d.test_fixtures && matches!(&d.on, On::Library(l) if l.name == "ext") && d.exclude == [("org.hamcrest".to_string(), None)]));

    let jvm = p.module(":jvm-fixtures").unwrap();
    assert!(jvm.testing.fixtures.as_ref().is_some_and(|f| f.enabled && !f.android_resources));
}

#[test]
fn library_and_standalone_android_test_settings_survive_import() {
    use tandoor_xdl::project::{ModuleKind, On};
    let mut data = model();
    // Make :core:data the target application and :core:keys a helper application.
    data["modules"][0]["kind"] = json!("androidApplication");
    data["modules"][0]["android"]["applicationId"] = json!("org.example.app");
    data["modules"][0]["android"]["versionCode"] = json!(1);
    data["modules"][0]["android"]["resourcePrefix"] = Value::Null;
    data["modules"][1]["kind"] = json!("androidApplication");
    data["modules"][1]["android"]["applicationId"] = json!("org.example.helper");
    data["modules"][1]["android"]["versionCode"] = json!(1);
    data["modules"][1]["android"]["resourcePrefix"] = Value::Null;
    // Configure :home (androidLibrary) with library device test settings and mixed helpers.
    data["modules"][2]["android"]["tests"] = json!({
        "targetSdk": 36, "testNamespace": "org.example.home.checks",
        "testApplicationId": "org.example.home.custom.test", "runner": "androidx.test.runner.AndroidJUnitRunner",
        "runnerArguments": {"mode": "library"}, "noAnimations": true
    });
    data["modules"][2]["android"]["flavors"][0]["testApplicationId"] = json!("org.example.home.demo.test");
    data["modules"][2]["android"]["flavors"][0]["testRunner"] = json!("org.example.DemoRunner");
    data["modules"][2]["declared"]["androidTestUtil"] = json!([
        {"files": ["/p/home/fixtures/local.apk"]},
        {"lib": "com.example:helper:1.0"},
        {"module": ":core:keys"}
    ]);
    // Add a standalone com.android.test module using targetProjectPath (without testedApks) and selfInstrumenting.
    data["modules"].as_array_mut().unwrap().push(json!({
        "path": ":bench", "dir": "bench", "kind": "androidTest", "plugins": [],
        "declared": {
            "implementation": [{"lib": "androidx.test:runner:1.6.2"}],
            "androidTestUtil": [{"lib": "com.example:helper:1.0"}, {"module": ":core:keys"}]
        },
        "android": {
            "namespace": "org.example.bench", "applicationId": "org.example.bench.app",
            "compileSdk": 37, "minSdk": 24, "targetSdk": 36, "buildTools": "36.0.0", "desugar": false,
            "targetProjectPath": ":core:data", "selfInstrumenting": true,
            "features": {}, "flavors": [
                {"name": "demo", "dimension": "content"}, {"name": "prod", "dimension": "content"}
            ],
            "buildTypes": [
                {"name": "debug", "debuggable": true, "minify": false, "coverage": false},
                {"name": "release", "debuggable": false, "minify": false, "coverage": false}
            ],
            "tests": {"runner": "androidx.test.runner.AndroidJUnitRunner", "runnerArguments": {"suite": "bench"}, "noAnimations": true},
            "packaging": {"excludes": [], "pickFirsts": [], "merges": []}
        },
        "tasks": {"java": {"source": "17", "target": "17"}, "kotlin": {"free": [], "jvmTarget": "17", "optIn": [], "pluginOptions": []}}
    }));

    let done = convert(&data, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));

    let home = p.module(":home").unwrap();
    assert_eq!(home.kind, ModuleKind::AndroidLibrary);
    assert_eq!(home.testing.target_sdk, Some(36));
    assert_eq!(home.testing.test_namespace.as_deref(), Some("org.example.home.checks"));
    assert!(home.testing.animations_disabled);
    assert_eq!(home.testing.helpers.len(), 3);
    assert!(matches!(&home.testing.helpers[0], On::File(f) if f == "fixtures/local.apk"));
    assert!(matches!(&home.testing.helpers[1], On::Library(l) if l.to_string() == "com.example:helper:1.0"));
    assert!(matches!(&home.testing.helpers[2], On::Module(m) if m == ":core:keys"));
    let demo = home.variants().into_iter().find(|v| v.name == "demoDebug").unwrap();
    let dev = home.android.as_ref().unwrap().device_for(&demo, &home.testing);
    assert_eq!(dev.test_id.as_deref(), Some("org.example.home.demo.test"));
    assert_eq!(dev.runner.as_deref(), Some("org.example.DemoRunner"));
    assert_eq!(p.outside.text(&dev.runner_arguments[0].1).unwrap(), "library");

    let bench = p.module(":bench").unwrap();
    assert_eq!(bench.kind, ModuleKind::AndroidTest);
    let ba = bench.android.as_ref().unwrap();
    assert_eq!(ba.tested_app.as_deref(), Some(":core:data"));
    assert!(ba.self_instrumenting);
    assert_eq!(ba.application_id.as_deref(), Some("org.example.bench.app"));
    assert_eq!(bench.testing.runner.as_deref(), Some("androidx.test.runner.AndroidJUnitRunner"));
    assert_eq!(p.outside.text(&bench.testing.runner_arguments[0].1).unwrap(), "bench");
    assert_eq!(bench.testing.helpers.len(), 2);

    let odd: Vec<_> = compare(&data, &p).into_iter()
        .filter(|l| l.module == ":bench" && !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging") && l.what != "dependency")
        .collect();
    assert!(odd.is_empty(), "{odd:#?}");
}

#[test]
fn aidl_and_java_annotation_processors_round_trip() {
    use tandoor_xdl::project::{Bucket, On, Scope};
    let mut data = model();
    // :core:data enables AIDL with a custom AIDL folder and Java annotationProcessor + testAnnotationProcessor + -A options.
    let lib = &mut data["modules"][0];
    lib["android"]["features"]["aidl"] = json!(true);
    lib["android"]["sourceSets"] = json!({
        "main": {
            "aidl": ["/p/core/data/src/main/aidl", "/p/core/data/extra-aidl"],
        }
    });
    lib["declared"]["annotationProcessor"] = json!([{"lib": "com.example:main-apt:1.0"}]);
    lib["declared"]["demoAnnotationProcessor"] = json!([{"lib": "com.example:demo-apt:1.0"}]);
    lib["declared"]["testAnnotationProcessor"] = json!([{"lib": "com.example:test-apt:1.0"}]);
    lib["declared"]["testFixturesAnnotationProcessor"] = json!([{"lib": "com.example:tf-apt:1.0"}]);
    lib["declared"]["androidTestAnnotationProcessor"] = json!([{"lib": "com.example:dev-apt:1.0"}]);
    lib["tasks"]["java"]["args"] = json!(["-XDstringConcat=inline", "-Amy.prefix=Hello", "-Amy.flag"]);

    let done = convert(&data, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let text = file("core/data/tandoor.xdl");
    for part in [
        "aidl {}",
        "\"extra-aidl\"",
        "annotationProcessor [\"com.example:main-apt:1.0\"]",
        "\"com.example:demo-apt:1.0\"",
        "\"com.example:test-apt:1.0\"",
        "\"com.example:tf-apt:1.0\"",
        "\"com.example:dev-apt:1.0\"",
        "\"my.prefix\": \"Hello\"",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert!(!done.notes.iter().any(|n| n.contains("aidl") || n.contains("AnnotationProcessor") || n.contains("annotationProcessor")), "{:?}", done.notes);

    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), file("tandoor.xdl").into(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let odd: Vec<_> = compare(&data, &p)
        .into_iter()
        .filter(|l| l.module == ":core:data" && !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging"))
        .collect();
    assert!(odd.is_empty(), "{odd:#?}\n{text}");

    let m = p.module(":core:data").unwrap();
    assert!(m.features.aidl);
    assert!(m.sources.iter().any(|(set, folders)| set == "main" && folders.iter().any(|(k, d)| *k == "aidl" && d == "extra-aidl")));
    assert_eq!(m.processor_options, [("my.prefix".into(), "Hello".into()), ("my.flag".into(), "".into())]);
    // Unit tests keep testAnnotationProcessor and do NOT inherit main annotationProcessor.
    let unit = m.unit_tests();
    let unit_apt: Vec<_> = unit.dependencies.iter().filter(|d| d.bucket == Bucket::AnnotationProcessor).collect();
    assert_eq!(unit_apt.len(), 1);
    assert_eq!(unit_apt[0].scope, Scope::Unit);
    assert!(matches!(&unit_apt[0].on, On::Library(l) if l.name == "test-apt"));
}

#[test]
fn data_binding_round_trips_without_the_libraries_that_androids_plugin_adds() {
    use tandoor_xdl::project::{Bucket, DataBinding, On, Scope, ANDROID_PLUGIN};
    let mut data = model();
    let binding = |name: &str, v: &str| json!({"lib": format!("androidx.databinding:{name}:{v}")});
    let lib = &mut data["modules"][0];
    lib["android"]["features"] = json!({"dataBinding": true, "viewBinding": true});
    lib["android"]["tests"]["resources"] = json!(true);
    let api = lib["declared"]["api"].as_array_mut().unwrap();
    api.push(binding("viewbinding", ANDROID_PLUGIN));
    // Without databinding-ktx, as `dataBinding { addKtx = false }` leaves it.
    api.extend(["databinding-common", "databinding-runtime", "databinding-adapters"].map(|n| binding(n, "9.1.0")));
    lib["declared"]["annotationProcessor"] = json!([binding("databinding-compiler", "9.1.0"), {"lib": "com.example:main-apt:1.0"}]);
    for c in ["testAnnotationProcessor", "androidTestAnnotationProcessor"] {
        lib["declared"][c] = json!([binding("databinding-compiler", "9.1.0")]);
    }

    let done = convert(&data, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let file = |name: &str| done.files.iter().find(|f| f.0 == name).unwrap().1.as_str();
    let text = file("core/data/tandoor.xdl");
    for part in ["viewBinding {}", "dataBinding { version \"9.1.0\", addKtx false }", "annotationProcessor [\"com.example:main-apt:1.0\"]"] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert!(!text.contains("androidx.databinding"), "{text}");
    assert!(!done.notes.iter().any(|n| n.contains("databinding") || n.contains("dataBinding")), "{:?}", done.notes);

    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), file("tandoor.xdl").into(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let odd: Vec<_> = compare(&data, &p).into_iter().filter(|l| l.module == ":core:data" && !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging")).collect();
    assert!(odd.is_empty(), "{odd:#?}\n{text}");

    let m = p.module(":core:data").unwrap();
    assert_eq!(m.features.data_binding, Some(DataBinding { version: "9.1.0".into(), default_adapters: true, ktx: false }));
    let of = |m: &tandoor_xdl::project::Module, scope, bucket| m.dependencies.iter().filter(|d| (d.scope, d.bucket) == (scope, bucket)).filter_map(|d| match &d.on {
        On::Library(l) if l.group == "androidx.databinding" => Some(format!("{}:{}", l.name, l.version.as_deref().unwrap())), _ => None,
    }).collect::<Vec<_>>();
    // Gradle's order, which decides which of two libraries with the same class counts.
    assert_eq!(of(m, Scope::Main, Bucket::Api), [format!("viewbinding:{ANDROID_PLUGIN}").as_str(), "databinding-common:9.1.0", "databinding-runtime:9.1.0", "databinding-adapters:9.1.0"]);
    for scope in [Scope::Main, Scope::Device, Scope::Unit] {
        assert_eq!(of(m, scope, Bucket::AnnotationProcessor), ["databinding-compiler:9.1.0"], "{scope:?}");
    }
    // Tests on this computer have it because they have resources.
    let unit = m.unit_tests();
    assert!(unit.features.data_binding.is_some() && of(&unit, Scope::Unit, Bucket::AnnotationProcessor).len() == 1);
    let mut plain = m.clone();
    plain.testing.include_android_resources = false;
    assert!(plain.unit_tests().features.data_binding.is_none());

    // One side alone is told.
    data["modules"][0]["android"]["features"]["dataBinding"] = json!(false);
    assert!(compare(&data, &p).iter().any(|l| l.module == ":core:data" && l.what == "dataBinding" && !l.same()));
}

#[test]
fn root_module_and_library_only_models_round_trip() {
    let root_model = json!({
        "name": "single-lib",
        "root": "/work",
        "variant": "debug",
        "modules": [{
            "path": ":",
            "dir": "",
            "kind": "androidLibrary",
            "agp": "9.5.3",
            "plugins": [],
            "declared": {
                "api": [{"lib": "org.jetbrains.kotlin:kotlin-stdlib:2.3.0"}]
            },
            "android": {
                "namespace": "com.example.single",
                "compileSdk": 36,
                "minSdk": 24,
                "desugar": false,
                "consumerKeep": ["/work/consumer-rules.pro"],
                "features": {},
                "flavors": [],
                "buildTypes": [
                    {"name": "debug", "debuggable": true, "minify": false, "coverage": false},
                    {"name": "release", "debuggable": false, "minify": false, "coverage": false}
                ],
                "packaging": {"excludes": [], "pickFirsts": [], "merges": []}
            },
            "tasks": {
                "java": {"source": "17", "target": "17"},
                "kotlin": {"free": [], "jvmTarget": "17", "moduleName": "single-lib", "optIn": [], "pluginOptions": []}
            },
            "versions": {"kotlin": "2.3.0"}
        }]
    });
    let done = convert(&root_model, &Catalog::default()).unwrap();
    assert_eq!(done.files.len(), 1);
    assert_eq!(done.files[0].0, "tandoor.xdl");
    let text = &done.files[0].1;
    assert!(text.contains("project {") && text.contains("androidLibrary {"), "{text}");
    assert!(text.contains("androidPlugin \"9.5.3\""), "{text}");
    assert!(text.contains("consumerKeepRules [\"consumer-rules.pro\"]"), "{text}");
    assert!(!text.contains("modules ["), "{text}");
    let s = Sources::parse(Path::new("/work"), text.clone(), None, vec![]).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{e:?}"));
    let lines = compare(&root_model, &p);
    let unexplained: Vec<_> = lines.iter().filter(|l| !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging")).collect();
    assert!(unexplained.is_empty(), "{unexplained:#?}");
}

#[test]
fn kapt_scopes_and_options_round_trip_without_disclosing_argument_values() {
    use tandoor_xdl::project::{Bucket, Scope};
    let mut lib = library(":sample", &["org.jetbrains.kotlin.gradle.internal.Kapt3GradleSubplugin"], &[
        ("kapt", json!({"lib": "g:all:1"})),
        ("kaptDemo", json!({"lib": "g:demo:1"})),
        ("kaptDebug", json!({"lib": "g:debug:1"})),
        ("kaptDemoDebug", json!({"lib": "g:variant:1"})),
        ("kaptTest", json!({"lib": "g:tests:1"})),
        ("kaptTestDemoDebug", json!({"lib": "g:unitVariant:1"})),
    ], false);
    lib["kaptOptions"] = json!({"correctErrorTypes":true, "useBuildCache":false, "arguments":{"sample.key":"PRIVATE=x,y"}});
    lib["tasks"]["kapt"] = json!({"javacOptions":{"-Xmaxerrs":"128", "-Xmaxwarns":"0"}});
    let mut model = json!({"name":"sample", "root":"/p", "variant":"demoDebug", "modules":[lib]});
    let done = convert(&model, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let sources = Sources::parse(Path::new("."), done.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&sources).project().unwrap();
    let m = p.module(":sample").unwrap();
    let configs = |m: &tandoor_xdl::project::Module, variant: &str| {
        let v = m.variants().into_iter().find(|v| v.name == variant).unwrap();
        let mut names: Vec<_> = m.dependencies_in(Scope::Main, &v).filter(|d| d.bucket == Bucket::Kapt)
            .map(|d| d.configuration()).collect();
        names.sort();
        names
    };
    assert_eq!(configs(m, "prodRelease"), ["kapt"]);
    assert_eq!(configs(m, "demoDebug"), ["kapt", "kaptDebug", "kaptDemo", "kaptDemoDebug"]);
    assert_eq!(configs(&m.unit_tests(), "demoDebug"),
        ["kapt", "kaptDebug", "kaptDemo", "kaptDemoDebug", "kaptTest", "kaptTestDemoDebug"]);
    let mut agp = m.clone();
    agp.testing.separate_kapt = true;
    assert_eq!(configs(&agp.unit_tests(), "demoDebug"), ["kaptTest", "kaptTestDemoDebug"]);
    let opts = m.kotlin.kapt.as_ref().unwrap();
    assert!(opts.correct_error_types && !opts.use_build_cache);
    assert_eq!(opts.arguments["sample.key"], "PRIVATE=x,y");
    assert_eq!(opts.javac_options["-Xmaxerrs"], "128");
    assert_eq!(m.unit_tests().kotlin.kapt.unwrap().javac_options["-Xmaxwarns"], "0");
    let differences = |model: &Value| compare(model, &p).into_iter()
        .filter(|l| !l.same() && l.what.starts_with("kapt")).collect::<Vec<_>>();
    assert!(differences(&model).is_empty());
    for task in [json!({"javacOptions":{"-Xmaxerrs":"129", "-Xmaxwarns":"0"}}), json!({}), json!(null)] {
        let mut other = model.clone();
        other["modules"][0]["tasks"]["kapt"] = task;
        let diff = differences(&other);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].what, "kapt javacOptions");
    }
    model["modules"][0]["kaptOptions"]["arguments"]["sample.key"] = json!("PRIVATE!");
    let differences = differences(&model);
    assert_eq!(differences.len(), 1);
    assert!(!format!("{differences:?}").contains("PRIVATE"));
}

#[test]
fn ktlint_and_detekt_survive_import_unless_gradle_does_more() {
    const DETEKT: &str = "io.gitlab.arturbosch.detekt.DetektPlugin";
    const KTLINT: &str = "org.jlleitschuh.gradle.ktlint.KtlintPlugin";
    let tools = json!({
        "ktlint": {"odd": [], "version": "1.7.1", "ruleSets": ["io.nlopez.compose.rules:ktlint:0.4.27"], "exclude": ["**/generated/**"], "files": []},
        "detekt": {"odd": [], "version": "1.23.8", "plugins": ["a:rules:1", "a:more:1"], "config": ["config/detekt.yml"], "exclude": [], "files": [],
            "buildUponDefaultConfig": true, "allRules": false, "disableDefaultRuleSets": false},
    });
    let mut m = model();
    for i in 1..4 {
        let x = &mut m["modules"][i];
        x["plugins"].as_array_mut().unwrap().extend([json!(DETEKT), json!(format!("{KTLINT}_Decorated"))]);
        x["staticTools"] = tools.clone();
        x["declared"]["detektPlugins"] = json!([{"lib": "a:rules:1"}, {"lib": "a:more:1"}]);
        x["declared"]["ktlintRuleset"] = json!([{"lib": "io.nlopez.compose.rules:ktlint:0.4.27"}]);
    }
    m["modules"][1]["staticTools"]["ktlint"]["baseline"] = json!("ktlint-baseline.xml");
    m["modules"][2]["staticTools"]["detekt"]["config"] = json!(["config/detekt.yml", "config/home.yml"]);
    // Something of the project's own keeps the whole tool with Gradle, and says so.
    m["modules"][3]["staticTools"]["ktlint"]["odd"] = json!(["it does not fail"]);
    // Without its word on what the plugin does, the plugin is unknown.
    m["modules"][4]["plugins"].as_array_mut().unwrap().push(json!(DETEKT));

    let done = convert(&m, &Catalog::parse("libs", CATALOG).unwrap()).unwrap();
    let about: Vec<_> = done.notes.iter().filter(|n| ["ktlint", "detekt"].iter().any(|t| n.to_lowercase().contains(t))).collect();
    assert_eq!(about, [":search: ktlint stays with Gradle: it does not fail", ":settings: Tandoor has no word for the plugin DetektPlugin"]);
    let files = done.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let root = &done.files.iter().find(|f| f.0 == "tandoor.xdl").unwrap().1;
    // What all agree on stands once.
    assert_eq!((root.matches("Ktlint {").count(), root.matches("Detekt {").count(), root.matches("1.23.8").count()), (1, 1, 1), "{root}");
    let s = Sources::parse(Path::new("."), root.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let libraries = |l: &[tandoor_xdl::catalog::Library]| l.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    for (path, baseline, config) in [
        (":core:keys", Some("ktlint-baseline.xml"), &["config/detekt.yml"][..]),
        (":home", None, &["config/detekt.yml", "config/home.yml"][..]),
        (":search", None, &["config/detekt.yml"][..]),
    ] {
        let f = &p.module(path).unwrap().features;
        let d = f.detekt.as_ref().unwrap();
        assert_eq!((d.version.as_str(), libraries(&d.plugins), &d.config[..]), ("1.23.8", vec!["a:rules:1".to_string(), "a:more:1".into()], &config.iter().map(|c| c.to_string()).collect::<Vec<_>>()[..]), "{path}");
        assert!(d.build_upon_default && !d.all_rules && !d.disable_defaults);
        assert_eq!(f.ktlint.is_none(), path == ":search");
        let Some(k) = &f.ktlint else { continue };
        assert_eq!((k.version.as_str(), libraries(&k.rule_sets), k.baseline.as_deref()), ("1.7.1", vec!["io.nlopez.compose.rules:ktlint:0.4.27".to_string()], baseline));
        assert_eq!(k.files.exclude, ["**/generated/**"]);
    }
    for path in [":core:data", ":settings"] {
        let f = &p.module(path).unwrap().features;
        assert!(f.detekt.is_none() && f.ktlint.is_none(), "{path}");
    }
}

#[test]
fn dynamic_features_and_asset_packs_survive_import() {
    let mut app = library(":app", &[], &[("assetPackFiles", json!({"module": ":levels"})), ("releaseReverseMetadataValues", json!({"module": ":maps"}))], false);
    let mut maps = library(":maps", &[], &[("implementation", json!({"module": ":app"}))], false);
    app["kind"] = json!("androidApplication");
    maps["kind"] = json!("dynamicFeature");
    for m in [&mut app, &mut maps] {
        m["android"].as_object_mut().unwrap().remove("resourcePrefix");
    }
    app["android"]["versionCode"] = json!(1);
    app["android"]["applicationId"] = json!("org.example.app");
    app["android"]["dynamicFeatures"] = json!([":maps"]);
    app["android"]["assetPacks"] = json!([":levels", ":start"]);
    maps["android"]["buildTypes"][1]["keep"] = json!(["/p/maps/maps.pro"]);
    let pack = |name: &str, delivery: &str| json!({"path": format!(":{name}"), "dir": name, "kind": "assetPack", "plugins": ["com.android.build.gradle.internal.plugins.AssetPackPlugin", "com.android.build.gradle.AssetPackPlugin"], "pack": {"name": name, "delivery": delivery, "instant": null}});
    let mut root = model();
    root["modules"] = json!([app, maps, pack("levels", "on-demand"), pack("start", "install-time")]);
    let catalog = Catalog::parse("libs", CATALOG).unwrap();
    let made = convert(&root, &catalog).unwrap();
    assert!(!made.notes.iter().any(|n| n.contains("is not known")), "{:?}", made.notes);
    let file = |dir: &str| made.files.iter().find(|f| f.0 == format!("{dir}/tandoor.xdl")).unwrap_or_else(|| panic!("{dir}")).1.as_str();
    assert!(file("app").contains("dynamicFeatures [:projects.maps]") && file("app").contains("assetPacks [:projects.levels, :projects.start]"), "{}", file("app"));
    assert!(file("maps").starts_with("dynamicFeature {") && file("maps").contains("maps.pro"), "{}", file("maps"));
    assert_eq!(file("levels"), "assetPack {\n  packName \"levels\"\n  deliveryType \"on-demand\"\n}\n");

    let files = made.files[1..].iter().map(|(f, t)| (f.trim_end_matches("/tandoor.xdl").to_string(), t.clone())).collect();
    let s = Sources::parse(Path::new("."), made.files[0].1.clone(), Some(CATALOG), files).unwrap();
    let p = Evaluated::new(&s).project().unwrap_or_else(|e| panic!("{}", e[0]));
    let lines = compare(&root, &p);
    let differ = |l: &[tandoor_xdl::compare::Line]| l.iter().filter(|l| !l.same() && l.reason.is_empty() && !l.what.starts_with("packaging")).map(|l| (l.module.clone(), l.what.clone())).collect::<Vec<_>>();
    assert_eq!(differ(&lines), []);
    // The order of the features counts, and so does when a pack comes.
    root["modules"][0]["android"]["dynamicFeatures"] = json!([":other", ":maps"]);
    root["modules"][2]["pack"]["delivery"] = json!("fast-follow");
    let wrong = differ(&compare(&root, &p));
    assert!(wrong.contains(&(":app".into(), "dynamicFeatures".into())) && wrong.contains(&(":levels".into(), "deliveryType".into())), "{wrong:?}");
}
