//! A small project of its own: loading, Tandoor's own checks, values with their origins, and edits.

use tandoor_xdl::edit::{plan, Op, Plan, Refusal};
use tandoor_xdl::outside::Given;
use tandoor_xdl::project::*;
use std::path::Path;

const CATALOG: &str = r#"
[versions]
kotlin = "2.3.0"
hilt = "2.59"
[libraries]
junit = "junit:junit:4.13.2"
hilt-android = { module = "com.google.dagger:hilt-android", version.ref = "hilt" }
hilt-core = { module = "com.google.dagger:hilt-core", version.ref = "hilt" }
hilt-compiler = { module = "com.google.dagger:hilt-compiler", version.ref = "hilt" }
compose-bom = { module = "androidx.compose:compose-bom", version = "2025.09.01" }
compose-ui = { module = "androidx.compose.ui:ui" }
compose-tooling = { module = "androidx.compose.ui:ui-tooling" }
okhttp = "com.squareup.okhttp3:okhttp:4.12.0"
"#;

const ROOT: &str = r#"project {
  name "small"
  tools { kotlin :libs.versions.kotlin }

  defaults [
    Module { java 11 },
    // Every Android module.
    Android { compileSdk 37, minSdk 24 },
    androidLibrary {
      resourcePrefix :fromModulePath
      flavors { put [demo: { dimension :content }, prod: { dimension :content }] }
      testDependencies { unit { implementation { append [:libs.junit] } } }
    },
    Compose {
      dependencies { implementation { append [{ platform :libs.compose.bom }, :libs.compose.ui] } }
      buildTypes {
        put [debug: { dependencies { implementation { append [:libs.compose.tooling] } } }]
      }
    },
    HiltAndroid {
      dependencies {
        implementation { append [:libs.hilt.android] }
        ksp { append [:libs.hilt.compiler] }
      }
    },
    HiltJvm {
      dependencies {
        implementation { append [:libs.hilt.core] }
        ksp { append [:libs.hilt.compiler] }
      }
    },
  ]

  presets [
    feature: androidLibrary {
      hilt {}
      dependencies { implementation { append [:projects.core.data] } }
    },
    screen: feature { compose {} },
  ]
}
"#;

const APP: &str = r#"androidApplication {
  applicationId "org.example.app"
  namespace "org.example.app"
  versionCode 3

  flavors [demo: { dimension :content, applicationIdSuffix ".demo" }, prod: { dimension :content }]
  buildTypes [
    release: { minify { property "minify", otherwise true }, keepRules [:androidOptimize, "r.pro"] },
    staging: { like :release, fallbacks [:release], debuggable true },
  ]
  buildConfig [
    URL: { localProperty "URL", otherwise "http://example.com" },
    LIMIT: 5,
    BIG: { type "long", value "3L" },
  ]

  compose {}
  hilt {}

  dependencies {
    implementation [
      :projects.feature.home, // the first screen
      { library :libs.okhttp, exclude ["org.jetbrains.kotlin"] },
    ]
  }
}
"#;

const DATA: &str = "androidLibrary {\n  namespace \"org.example.data\"\n\n  dependencies { api [:projects.core.model-types] }\n}\n";
const MODEL: &str = "jvmLibrary {\n  java 17\n\n  hilt {}\n}\n";
const HOME: &str = "screen { namespace \"org.example.home\" }\n";

fn sources_with(root: &str, change: &[(&str, &str)]) -> Result<Sources, Vec<tandoor_xdl::diag::Diag>> {
    let mut files = vec![("app", APP), ("core/data", DATA), ("core/model-types", MODEL), ("feature/home", HOME)];
    for (dir, text) in change {
        files.retain(|f| f.0 != *dir);
        files.push((dir, text));
    }
    Sources::parse(Path::new("."), root.into(), Some(CATALOG), files.into_iter().map(|(d, t)| (d.into(), t.into())).collect())
}

fn sources() -> Sources {
    sources_with(ROOT, &[]).unwrap()
}

fn errors(root: &str, change: &[(&str, &str)]) -> String {
    let all = match sources_with(root, change) {
        Ok(s) => Evaluated::new(&s).project().err().unwrap_or_default(),
        Err(e) => e,
    };
    all.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_fixture_is_canonical() {
    for (name, text) in [("root", ROOT), ("app", APP), ("data", DATA), ("model", MODEL), ("home", HOME)] {
        assert_eq!(tandoor_xdl::format::format(name, text).unwrap(), text, "{name}");
    }
}

#[test]
fn modules_are_fully_evaluated() {
    let s = sources();
    let p = Evaluated::new(&s).project().unwrap();
    assert_eq!((p.name.as_str(), p.kotlin_version.as_str()), ("small", "2.3.0"));
    assert_eq!(p.modules.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(), [":app", ":core:data", ":core:model-types", ":feature:home"]);

    let deps = |path: &str| -> Vec<String> {
        p.module(path).unwrap().dependencies.iter().map(|d| {
            let on = match &d.on {
                On::Module(m) => m.clone(),
                On::Library(l) => l.to_string(),
                On::Platform(l) => format!("BOM {l}"),
                On::File(f) => f.clone(),
            };
            format!("{} {on} {} {}", d.configuration(), d.from, d.via.unwrap_or("-"))
        }).collect()
    };
    // The defaults, then the presets and the file from top to bottom; a feature stands where its block does.
    assert_eq!(deps(":feature:home"), [
        "testImplementation junit:junit:4.13.2 tandoor.xdl:12 -",
        "implementation com.google.dagger:hilt-android:2.59 tandoor.xdl:22 hilt",
        "ksp com.google.dagger:hilt-compiler:2.59 tandoor.xdl:23 hilt",
        "implementation :core:data tandoor.xdl:37 -",
        "implementation BOM androidx.compose:compose-bom:2025.09.01 tandoor.xdl:15 compose",
        "implementation androidx.compose.ui:ui tandoor.xdl:15 compose",
        "debugImplementation androidx.compose.ui:ui-tooling tandoor.xdl:17 compose",
        "api org.jetbrains.kotlin:kotlin-stdlib:2.3.0 feature/home/tandoor.xdl:1 kotlin",
    ]);
    assert!(deps(":core:model-types").contains(&"implementation com.google.dagger:hilt-core:2.59 tandoor.xdl:28 hilt".to_string()));

    let home = p.module(":feature:home").unwrap();
    assert_eq!(home.preset.as_deref(), Some("screen"));
    assert_eq!((home.java, p.module(":core:model-types").unwrap().java), (11, 17));
    assert_eq!(home.android.as_ref().unwrap().resource_prefix.as_deref(), Some("feature_home_"));
    assert!(home.features.compose.is_some() && home.features.hilt.as_ref().unwrap().aggregate);
    assert_eq!(home.variants().iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["demoDebug", "demoRelease", "prodDebug", "prodRelease"]);
    let debug = &home.variants()[0];
    assert_eq!(home.dependencies_in(Scope::Main, debug).count(), 7);

    let app = p.module(":app").unwrap();
    let a = app.android.as_ref().unwrap();
    assert_eq!(app.dependencies.iter().find(|d| matches!(&d.on, On::Library(l) if l.name == "okhttp")).unwrap().exclude, [("org.jetbrains.kotlin".to_string(), None)]);
    let Some(Given::From(minify)) = &a.build_types[1].minify else { panic!() };
    assert_eq!((minify.name.as_str(), minify.otherwise.as_deref(), minify.at.as_str()), ("minify", Some("true"), "app/tandoor.xdl:8"));
    let staging = &a.build_types[2];
    assert!(staging.name == "staging" && staging.debuggable && staging.minify.is_some());
    assert_eq!(staging.keep_rules, [KeepRules::Sdk("proguard-android-optimize.txt"), KeepRules::File("r.pro".into())]);
    let c: Vec<_> = a.build_config.as_ref().unwrap().iter().map(|c| (c.name.as_str(), c.java_type.as_str())).collect();
    assert_eq!(c, [("URL", "String"), ("LIMIT", "int"), ("BIG", "long")]);
}

#[test]
fn profileable_distinguishes_absence_inheritance_and_explicit_opt_out() {
    let app = r#"androidApplication {
  namespace "sample.app"
  applicationId "sample.app"
  buildTypes [
    benchmarkRelease: { like :release, profileable true },
    inherited: { like :benchmarkRelease },
    normal: { like :benchmarkRelease, profileable false },
  ]
}"#;
    let sources = sources_with(ROOT, &[("app", app)]).unwrap();
    let p = Evaluated::new(&sources).project().unwrap();
    let types = &p.module(":app").unwrap().android.as_ref().unwrap().build_types;
    let value = |name: &str| types.iter().find(|t| t.name == name).unwrap().profileable;
    assert_eq!(value("debug"), None);
    assert_eq!(value("release"), None);
    assert_eq!(value("benchmarkRelease"), Some(true));
    assert_eq!(value("inherited"), Some(true));
    assert_eq!(value("normal"), Some(false));
    let library = r#"androidLibrary { namespace "sample.lib", buildTypes [release: { profileable true }] }"#;
    assert!(errors(ROOT, &[("core/data", library)]).contains("profileable requires an Android application"));
}

#[test]
fn google_services_are_needed_unless_a_build_type_is_listed() {
    let app = |services: &str| format!("androidApplication {{\n  namespace \"a.app\"\n  applicationId \"a.app\"\n  buildTypes [preview: {{ like :debug, fallbacks [:debug] }}]\n{services}}}\n");
    let read = |services: &str| {
        let sources = Sources::parse(Path::new("."), ROOT.into(), Some(CATALOG), vec![("app".into(), app(services))]).unwrap();
        Evaluated::new(&sources).project().map(|p| p.module(":app").unwrap().features.google_services.clone())
    };
    assert_eq!(read("").unwrap(), None);
    assert_eq!(read("  googleServices {}\n").unwrap(), Some(GoogleServices::default()));
    // `preview` is like debug, and still not optional.
    assert_eq!(read("  googleServices { optionalIn [:debug] }\n").unwrap().unwrap().optional_in, ["debug"]);
    let e = read("  googleServices { optionalIn [:debug, :previw] }\n").unwrap_err();
    assert!(e[0].to_string().contains("there is no build type ':previw'") && e[0].to_string().contains("'preview'"), "{}", e[0]);
}

#[test]
fn about_libraries_is_one_raw_android_json_resource() {
    let load = |path: &str| {
        let data = DATA.replacen('{', &format!("{{\n  aboutLibrariesResource \"{path}\""), 1);
        errors(ROOT, &[("core/data", &data)])
    };
    assert_eq!(load("raw/about_libraries2.json"), "");
    for path in ["../raw/index.json", "raw/../index.json", "raw/name.txt", "raw/1.json", "raw/.json", "raw/Name.json"] {
        let e = load(path);
        assert!(e.contains("invalid aboutLibrariesResource"), "{path}: {e}");
    }
}

#[test]
fn errors_say_what_and_where() {
    let one = |change: &[(&str, &str)]| errors(ROOT, change);
    assert_eq!(one(&[]), "");
    // A plain list in a rule would throw away what other rules add.
    let plain = ROOT.replace("implementation { append [:projects.core.data] }", "implementation [:projects.core.data]");
    let e = errors(&plain, &[]);
    assert!(e.starts_with("tandoor.xdl:37:"), "{e}");
    assert!(e.contains("append"), "{e}");
    let e = one(&[("core/data", "androidLibrary {\n  namespase \"x\"\n}\n")]);
    assert!(e.contains("core/data/tandoor.xdl:2:3") && e.contains("did you mean 'namespace'"), "{e}");
    let e = one(&[("core/data", "androidLibrary {\n}\n")]);
    assert!(e.contains("core/data/tandoor.xdl:1") && e.contains("'namespace'"), "{e}");
    let data = |d: &str| one(&[("core/data", &format!("androidLibrary {{\n  namespace \"x\"\n  dependencies {{ api [{d}] }}\n}}\n"))]);
    assert_eq!(data(":projects.core.modelTypes"), "core/data/tandoor.xdl:3:23: there is no module :projects.core.modelTypes; did you mean ':projects.core.model-types'?\n  fix: a module is a folder with a tandoor.xdl, here core/modelTypes/tandoor.xdl");
    assert_eq!(data(":libs.okhtp"), "core/data/tandoor.xdl:3:23: :libs.okhtp is not in gradle/libs.versions.toml; did you mean ':libs.okhttp'?\n  fix: a library is :libs.name, a module is :projects.folder");
    assert_eq!(data(":projects.app").lines().next().unwrap(), "core/data/tandoor.xdl:3:1: modules depend on each other in a circle: :app -> :feature:home -> :core:data -> :app");
    assert_eq!(data("\"okhttp\"").lines().next().unwrap(), "core/data/tandoor.xdl:3:23: \"okhttp\" is not a library");
    // Modules that do not fit each other.
    let e = one(&[("core/model-types", "jvmLibrary { dependencies { api [:projects.core.data] } }")]);
    assert!(e.contains(":core:model-types has no Android, so it cannot use the Android module :core:data"), "{e}");
    let e = one(&[("app", &APP.replace("  flavors [demo: { dimension :content, applicationIdSuffix \".demo\" }, prod: { dimension :content }]\n", ""))]);
    assert!(e.contains(":feature:home has the flavors demo, prod in 'content', and :app does not say which one it takes\n  fix: write `missingDimensions [content: [:demo]]` in app/tandoor.xdl"), "{e}");
    let e = one(&[("app", &APP.replace("fallbacks [:release], ", ""))]);
    assert!(e.contains(":app has build type 'staging', and :feature:home has none of that name"), "{e}");
    let e = one(&[("app", &APP.replace("like :release", "like :relaese"))]);
    assert!(e.contains("did you mean 'release'"), "{e}");
}

#[test]
fn every_value_knows_its_place() {
    let s = sources();
    let e = Evaluated::new(&s);
    let all = e.shown(s.find(":feature:home").unwrap());
    let get = |p: &str| all.iter().find(|v| v.path == p).map(|v| format!("{} {}:{} {}", v.value, v.file, v.line, v.by)).unwrap_or_default();
    assert_eq!(get("namespace"), "\"org.example.home\" feature/home/tandoor.xdl:1 file");
    assert_eq!(get("java"), "11 tandoor.xdl:6 default trait Module");
    assert_eq!(get("compose"), "{} tandoor.xdl:39 preset screen");
    assert_eq!(get("dependencies.implementation[0]"), ":projects.core.data tandoor.xdl:37 preset feature");
    assert_eq!(get("hilt.dependencies.ksp[0]"), ":libs.hilt.compiler tandoor.xdl:23 default extension hilt");
    assert_eq!(get("flavors[\"demo\"].dimension"), ":content tandoor.xdl:11 default root androidLibrary");
    assert!(get("hilt.aggregate").ends_with(" schema"));
    let json = e.json();
    assert_eq!(json["errors"].as_array().unwrap().len(), 0);
    assert_eq!(json["modules"][3]["preset"], "screen");
    assert_eq!(json["project"][0]["value"], "small");
}

fn edited(file: &str, ops: &str) -> Plan {
    plan(&sources(), file, &Op::read(ops).unwrap(), None).unwrap_or_else(|e| panic!("{e}"))
}

fn refused(file: &str, ops: &str) -> String {
    plan(&sources(), file, &Op::read(ops).unwrap(), None).err().map(|e| e.to_string()).unwrap_or_default()
}

/// The lines that an edit adds and takes away.
fn lines(p: &Plan) -> Vec<&str> {
    p.diff.lines().skip(2).filter(|l| l.starts_with(['+', '-'])).collect()
}

#[test]
fn set() {
    let p = edited(":app", r#"{"op": "set", "node": "versionCode", "literal": "4"}"#);
    assert_eq!(lines(&p), ["-  versionCode 3", "+  versionCode 4"]);
    assert_eq!(p.changed.len(), 1);
    assert_eq!((p.changed[0].values[0].before.as_deref(), p.changed[0].values[0].after.as_deref()), (Some("3"), Some("4")));
    // Not written yet: it goes to its place in the order of the schema, with the blocks around it.
    let p = edited("app", r#"[{"op": "set", "node": "minSdk", "literal": "26"}, {"op": "set", "node": "testing.device.runner", "literal": "\"r.R\""}]"#);
    assert_eq!(lines(&p), ["+  minSdk 26", "+  testing { device { runner \"r.R\" } }"]);
    // A default has flavors, so the file adds to them.
    let p = edited(":core:data", r#"{"op": "set", "node": "flavors[demo].dependencies.implementation", "literal": "[:libs.okhttp]"}"#);
    assert_eq!(lines(&p), ["+  flavors { put [demo: { dependencies { implementation [:libs.okhttp] } }] }"]);
    let p = edited(":app", r#"{"op": "set", "node": "buildConfig[NEW]", "literal": "true"}"#);
    assert_eq!(lines(&p), ["+    NEW: true,"]);
    let p = edited(":core:data", r#"{"op": "set", "node": "hilt", "literal": "{}"}"#);
    assert_eq!(lines(&p), ["+  hilt {}"]);
    assert!(p.changed[0].values.iter().any(|v| v.path == "hilt.dependencies.implementation"));

    assert!(refused(":app", r#"{"op": "set", "node": "minSdk", "literal": "\"26\""}"#).contains("would break the build file"));
    assert!(refused(":app", r#"{"op": "set", "node": "minSdc", "literal": "26"}"#).contains("did you mean 'minSdk'"));
    // A later operation may complete an earlier one.
    let two = r#"[{"op": "set", "node": "protobuf.lite", "literal": "true"}, {"op": "set", "node": "protobuf.protoc", "literal": "\"a:b:1\""}]"#;
    assert!(edited(":core:model-types", two).text.contains("protobuf { protoc \"a:b:1\", lite true }"));
    assert!(refused(":core:model-types", r#"{"op": "set", "node": "protobuf.lite", "literal": "true"}"#).contains("missing required property 'protoc'"));
    // All or nothing.
    assert!(refused(":app", r#"[{"op": "set", "node": "minSdk", "literal": "26"}, {"op": "set", "node": "java", "literal": "x"}]"#).starts_with("operation 2"));
}

#[test]
fn add_element() {
    let p = edited(":app", r#"{"op": "addElement", "node": "dependencies.implementation", "literal": ":projects.core.data"}"#);
    assert_eq!(lines(&p), ["+      :projects.core.data,"]);
    let p = edited(":core:data", r#"{"op": "addElement", "node": "dependencies.api", "literal": ":libs.okhttp"}"#);
    assert_eq!(lines(&p), ["-  dependencies { api [:projects.core.model-types] }", "+  dependencies { api [:projects.core.model-types, :libs.okhttp] }"]);
    // Inherited elements stay.
    let p = edited(":feature:home", r#"{"op": "addElement", "node": "dependencies.implementation", "literal": ":libs.okhttp"}"#);
    assert!(p.text.contains("dependencies { implementation { append [:libs.okhttp] } }"), "{}", p.text);
    assert_eq!(p.changed[0].values[0].after.as_deref(), Some("[:projects.core.data, :libs.okhttp]"));
    assert!(refused(":feature:home", r#"{"op": "addElement", "node": "dependencies.implementation", "literal": ":projects.core.data"}"#).contains("already there"));
    assert!(refused(":core:data", r#"{"op": "addElement", "node": "dependencies.api", "literal": ":projects.app"}"#).contains("in a circle"));
}

#[test]
fn remove_element() {
    let p = edited(":app", r#"{"op": "removeElement", "node": "dependencies.implementation[1]"}"#);
    assert_eq!(lines(&p), ["-      { library :libs.okhttp, exclude [\"org.jetbrains.kotlin\"] },"]);
    // With its comment.
    let p = edited(":app", r#"{"op": "removeElement", "node": "dependencies.implementation", "literal": ":projects.feature.home"}"#);
    assert_eq!(lines(&p), ["-      :projects.feature.home, // the first screen"]);
    let p = edited(":core:data", r#"{"op": "removeElement", "node": "dependencies.api[0]"}"#);
    assert_eq!(lines(&p)[1], "+  dependencies { api [] }");
    let p = edited(":feature:home", r#"{"op": "removeElement", "node": "dependencies.implementation[0]"}"#);
    assert!(p.text.contains("implementation { remove [:projects.core.data] }"), "{}", p.text);
    let p = edited(":feature:home", r#"{"op": "removeElement", "node": "compose.dependencies.implementation[0]"}"#);
    assert!(p.text.contains("compose { dependencies { implementation { remove [{ platform :libs.compose.bom }] } } }"), "{}", p.text);
    // There and back again.
    let ops = r#"[{"op": "addElement", "node": "dependencies.ksp", "literal": "\"a:b:1\""}, {"op": "removeElement", "node": "dependencies.ksp[0]"}]"#;
    assert_eq!(edited(":app", ops).changed.len(), 1);
    let ops = r#"[{"op": "addElement", "node": "dependencies.implementation", "literal": "\"a:b:1\""}, {"op": "removeElement", "node": "dependencies.implementation[1]"}]"#;
    let p = edited(":feature:home", ops);
    assert!(p.changed.is_empty() && !p.text.contains("append"), "{}", p.text);
}

#[test]
fn apply_preset() {
    // `screen` would make :core:data depend on itself.
    assert!(refused(":core:data", r#"{"op": "applyPreset", "node": "", "preset": "screen"}"#).contains(":core:data depends on itself"));
    assert!(refused(":app", r#"{"op": "applyPreset", "node": "", "preset": "screen"}"#).contains("the preset is for androidLibrary"));
    assert!(refused(":app", r#"{"op": "applyPreset", "node": "", "preset": "scren"}"#).contains("did you mean 'screen'"));
    let other = "androidLibrary { namespace \"x\" }\n";
    let s = sources_with(ROOT, &[("other", other)]).unwrap();
    let p = plan(&s, "other", &Op::read(r#"{"op": "applyPreset", "node": "", "preset": "screen"}"#).unwrap(), None).unwrap();
    assert_eq!(p.text, "screen { namespace \"x\" }\n");
    assert!(p.changed[0].values.iter().any(|v| v.path == "dependencies.implementation" && v.before.is_none()));
}

#[test]
fn edits_of_the_project_reach_the_modules() {
    let p = edited("tandoor.xdl", r#"{"op": "set", "node": "defaults[Android].minSdk", "literal": "26"}"#);
    assert_eq!(lines(&p), ["-    Android { compileSdk 37, minSdk 24 },", "+    Android { compileSdk 37, minSdk 26 },"]);
    assert_eq!(p.changed.iter().map(|m| m.module.as_str()).collect::<Vec<_>>(), [":app", ":core:data", ":feature:home"]);
    let p = edited("tandoor.xdl", r#"{"op": "addElement", "node": "presets[feature].dependencies.implementation", "literal": ":libs.okhttp"}"#);
    assert_eq!(p.changed.iter().map(|m| m.module.as_str()).collect::<Vec<_>>(), [":feature:home"]);
    let p = edited("tandoor.xdl", r#"{"op": "set", "node": "defaults[HiltAndroid].aggregate", "literal": "false"}"#);
    assert_eq!(p.changed.iter().map(|m| m.module.as_str()).collect::<Vec<_>>(), [":app", ":feature:home"]);
    let p = edited("tandoor.xdl", r#"{"op": "removeElement", "node": "defaults[2].testDependencies.unit.implementation[0]"}"#);
    assert_eq!(p.changed.len(), 2);
    let p = edited("tandoor.xdl", r#"{"op": "set", "node": "defaultVariant", "literal": "\"demoDebug\""}"#);
    assert_eq!(lines(&p), ["+  defaultVariant \"demoDebug\""]);
}

#[test]
fn an_edit_changes_nothing_else() {
    // Not in canonical form: odd spaces, commas and comments stay.
    let odd = "androidLibrary {\n    namespace   \"x\" ,\n  // why\n  dependencies {\n      api [ :projects.core.model-types ,\n         \"a:b:1\", // last\n      ]\n  }\n}";
    let s = sources_with(ROOT, &[("core/data", odd)]).unwrap();
    let one = |ops: &str| plan(&s, ":core:data", &Op::read(ops).unwrap(), None).unwrap().text;
    assert_eq!(one(r#"{"op": "set", "node": "namespace", "literal": "\"y\""}"#), odd.replace("\"x\"", "\"y\""));
    assert_eq!(one(r#"{"op": "addElement", "node": "dependencies.api", "literal": "\"c:d:1\""}"#), odd.replace("// last\n", "// last\n         \"c:d:1\",\n"));
    assert_eq!(one(r#"{"op": "removeElement", "node": "dependencies.api[1]"}"#), odd.replace("         \"a:b:1\", // last\n", ""));
    assert_eq!(one(r#"{"op": "set", "node": "minSdk", "literal": "30"}"#), odd.replace("\"x\" ,\n", "\"x\" ,\n    minSdk 30\n"));
}

#[test]
fn a_changed_file_is_refused() {
    let s = sources();
    let ops = Op::read(r#"{"op": "set", "node": "java", "literal": "21"}"#).unwrap();
    let first = plan(&s, ":app", &ops, None).unwrap();
    assert!(plan(&s, ":app", &ops, Some(&first.before)).is_ok());
    assert!(matches!(plan(&s, ":app", &ops, Some(&first.after)), Err(Refusal::Stale { .. })));
}

/// Every value in effect can be set to what it is, and every element of a list taken out, each without a side effect.
/// `TANDOOR_XDL_PROJECT=<folder>` does it with a real project.
#[test]
fn every_value_can_be_edited() {
    let s = std::env::var("TANDOOR_XDL_PROJECT").map_or_else(|_| sources(), |d| Sources::read(Path::new(&d)).unwrap());
    let e = Evaluated::new(&s);
    let (mut set, mut removed, mut refusals) = (0, 0, std::collections::BTreeMap::<String, u32>::new());
    for (i, m) in s.modules.iter().enumerate() {
        for v in e.shown(i) {
            let element = v.path.ends_with(']') && v.path.rsplit('[').next().is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()));
            if !element && v.path.contains("[0]") || v.path.contains("].") && v.path.contains("implementation[") {
                continue;
            }
            if element {
                let list = &v.path[..v.path.rfind('[').unwrap()];
                match plan(&s, &m.path, &[Op::RemoveElement { node: v.path.clone(), literal: None }], None) {
                    Ok(p) => {
                        assert_eq!(p.changed.len(), 1, "{} {}", m.path, v.path);
                        let c = &p.changed[0].values;
                        assert!(c.len() == 1 && c[0].path == list, "{} {}: {c:?}", m.path, v.path);
                        assert_eq!(tandoor_xdl::format::format("x", &p.text).unwrap(), p.text);
                        // Adding it again gives the same elements, in a new order.
                        let back = [Op::RemoveElement { node: v.path.clone(), literal: None }, Op::AddElement { node: list.into(), literal: v.value.clone() }];
                        if let Err(e) = plan(&s, &m.path, &back, None) {
                            panic!("{} {}: {e}", m.path, v.path);
                        }
                        removed += 1;
                    }
                    Err(e) => *refusals.entry(e.to_string().lines().next().unwrap().rsplit(": ").next().unwrap().to_string()).or_default() += 1,
                }
            } else if !matches!(v.value.as_str(), "{}" | "[]" | "[:]") {
                let p = match plan(&s, &m.path, &[Op::Set { node: v.path.clone(), literal: v.value.clone() }], None) {
                    Ok(p) => p,
                    // One part of `{ property "x", otherwise 1 }` on its own does not say which record it is.
                    Err(e) if e.to_string().contains("ambiguous record value") => {
                        *refusals.entry("ambiguous record".into()).or_default() += 1;
                        continue;
                    }
                    Err(e) => panic!("{} {}: {e}", m.path, v.path),
                };
                assert!(p.changed.is_empty(), "{} {}: {:?}", m.path, v.path, p.changed);
                set += 1;
            }
        }
    }
    println!("{set} values set, {removed} elements removed and added again, refused: {refusals:?}");
    assert!(set > 20 && removed > 5);
}

#[test]
fn repositories() {
    let with = |r: &str| ROOT.replace("  tools {", &format!("  repositories [{r}]\n  tools {{"));
    let all = with(r#":google, "https://a.example/m2", { url "https://b.example/m2", only ["com.b.*"], exclusive true, user { env "U" }, password { env "P" } }, { url :mavenCentral, except ["com.b.*"] }, { url "https://c.example/m2", token { env "T" }, header "Private-Token" }"#);
    let r = Evaluated::new(&sources_with(&all, &[]).unwrap()).project().unwrap().repositories;
    assert_eq!(r.len(), 5);
    assert_eq!((&r[0].at, &r[1].at, &r[3].at), (&Address::Google, &Address::Url("https://a.example/m2".into()), &Address::MavenCentral));
    assert!(r[2].exclusive && r[2].only == ["com.b.*"] && matches!(&r[2].access, Some(Access::Login { user: Given::From(u), .. }) if u.name == "U"));
    assert_eq!(r[3].except, ["com.b.*"]);
    assert!(matches!(&r[4].access, Some(Access::Token { header, before: "", .. }) if header == "Private-Token"));
    for (bad, says) in [
        (r#"{ url "https://x.example", moduleDirectory "../[revision]", only ["a:b:1"], exclusive true }"#, "invalid moduleDirectory"),
        (r#"{ url "https://x.example", moduleDirectory "sdk-[revision]", only ["a:b:*"], exclusive true }"#, "exact coordinates"),
        (r#"{ url "https://x.example", moduleDirectory "sdk-[revision]", only ["a:b:1"] }"#, "exact coordinates"),
        (r#"{ url "https://x.example", user "u" }"#, "not a whole login"), (r#"{ url "https://x.example", exclusive true }"#, "must say for what"), (r#""https://u:p@x.example/m2""#, "not the address of a repository"), (r#""libs""#, "not the address of a repository")] {
        let e = errors(&with(bad), &[]);
        assert!(e.contains(says), "{e}");
    }
}

#[test]
fn rules_for_libraries() {
    let with = |r: &str| ROOT.replace("  tools {", &format!("  {r}\n  tools {{"));
    let p = Evaluated::new(&sources_with(&with(r#"force ["a:b:1"]
  replace ["c:d": "e:f:2", "g:h": :projects.core.data]"#), &[]).unwrap()).project().unwrap();
    assert_eq!(p.force.iter().map(|l| l.to_string()).collect::<Vec<_>>(), ["a:b:1"]);
    assert_eq!(p.replace[1], (("g".into(), "h".into()), On::Module(":core:data".into())));
    assert!(matches!(&p.replace[0].1, On::Library(l) if l.to_string() == "e:f:2"));
    for (bad, says) in [(r#"force ["a:b"]"#, "needs its version"), (r#"replace ["a:b:1": "c:d:1"]"#, "is not a library"), (r#"replace ["a:b": "c:d"]"#, "one library with its version")] {
        let e = errors(&with(bad), &[]);
        assert!(e.contains(says), "{e}");
    }
}

#[test]
fn one_flavor_cannot_supply_metro_to_every_variant() {
    let data = r#"androidLibrary {
  namespace "org.example.data"
  metro { version "1.6.1" }
  flavors { put [prod: { dependencies { implementation ["dev.zacsweers.metro:runtime:1.6.1"] } }] }
}
"#;
    let sources = sources_with(ROOT, &[("core/data", data)]).unwrap();
    let p = Evaluated::new(&sources).project().unwrap();
    let m = p.module(":core:data").unwrap();
    let demo = m.variants().into_iter().find(|v| v.name == "demoDebug").unwrap();
    assert!(m.dependencies_in(Scope::Main, &demo).any(|d| d.via == Some("metro")));
}

#[test]
fn generated_assets_parse_merge_and_validate() {
    let data = r#"androidLibrary {
  namespace "org.example.data"
  generatedAssets [
    configPatches: { sourceDir "inputs/patches", fromList { property "config_patches", otherwise "" } },
    shared: { from ["extra/a.json"], into "cfg", include ["**/*.json"], exclude ["**/draft/**"], flatten true },
  ]
  buildConfig [PATCHES: { assetNames "configPatches" }]
  flavors {
    put [
      demo: { generatedAssets [shared: { from ["demo/a.json"], into "demo-cfg" }] },
    ]
  }
  buildTypes [
    release: { generatedAssets [releaseOnly: { from ["rel/r.json"] }] },
    staging: { like :release },
  ]
}
"#;
    let sources = sources_with(ROOT, &[("core/data", data)]).unwrap();
    let p = Evaluated::new(&sources).project().unwrap();
    let m = p.module(":core:data").unwrap();
    let a = m.android.as_ref().unwrap();
    let demo_debug = m.variants().into_iter().find(|v| v.name == "demoDebug").unwrap();
    let demo_rules = a.generated_assets_for(&demo_debug);
    assert_eq!(demo_rules.keys().copied().collect::<Vec<_>>(), ["configPatches", "shared"]);
    assert!(demo_rules["configPatches"].from_list.is_some());
    assert_eq!(demo_rules["configPatches"].source_dir.as_deref(), Some("inputs/patches"));
    assert_eq!(a.build_config.as_ref().unwrap()[0].value, ConstantValue::AssetNames("configPatches".into()));
    assert_eq!(demo_rules["shared"].into, "demo-cfg");

    let prod_staging = m.variants().into_iter().find(|v| v.name == "prodStaging").unwrap();
    let staging_rules = a.generated_assets_for(&prod_staging);
    assert_eq!(staging_rules.keys().copied().collect::<Vec<_>>(), ["configPatches", "releaseOnly", "shared"]);
    assert_eq!(staging_rules["shared"].into, "cfg");
    assert!(staging_rules["shared"].flatten);

    for (bad, says) in [
        (r#"generatedAssets [empty: {}]"#, "must specify 'from', 'fromList' or 'fromProperty'"),
        (r#"generatedAssets [bad: { from ["a.json"], into "../escape" }]"#, "invalid 'into'"),
        (r#"generatedAssets ["a/b": { from ["a.json"] }]"#, "invalid generatedAssets name"),
        (r#"generatedAssets [bad: { fromList "", sourceDir "../outside" }]"#, "invalid sourceDir"),
        (r#"generatedAssets [bad: { fromList "", sourceDir "/outside" }]"#, "invalid sourceDir"),
        (r#"generatedAssets [bad: { fromList "", sourceDir "build/generated" }]"#, "invalid sourceDir"),
        (r#"generatedAssets [bad: { from [], sourceDir "cfg" }]"#, "requires fromList alone"),
        (r#"generatedAssets [bad: { fromList "", sourceDir "cfg", exclude ["*.tmp"] }]"#, "requires fromList alone"),
        (r#"generatedAssets [bad: { fromProperty "a b" }]"#, "invalid fromProperty"),
        (r#"generatedAssets [bad: { fromProperty "" }]"#, "invalid fromProperty"),
        (r#"generatedAssets [bad: { fromProperty "a", from [] }]"#, "requires fromProperty alone"),
        (r#"generatedAssets [bad: { fromProperty "a", include ["*.json"] }]"#, "requires fromProperty alone"),
        (r#"generatedAssets [bad: { fromProperty "a", fromList "", sourceDir "cfg" }]"#, "requires fromList alone"),
    ] {
        let mod_text = format!("androidLibrary {{\n  namespace \"org.example.data\"\n  {bad}\n}}\n");
        let e = errors(ROOT, &[("core/data", &mod_text)]);
        assert!(e.contains(says), "{bad}: {e}");
    }
}

#[test]
fn device_helpers_and_standalone_test_targets_must_be_other_applications() {
    let helper_self = format!("{APP}\n").replace("  compose {}", "  testing { device { helpers [:projects.app] } }\n  compose {}");
    assert!(errors(ROOT, &[("app", &helper_self)]).contains("cannot be its own device test helper"));
    let helper_lib = format!("{APP}\n").replace("  compose {}", "  testing { device { helpers [:projects.core.data] } }\n  compose {}");
    assert!(errors(ROOT, &[("app", &helper_lib)]).contains("device test helper :core:data must be an androidApplication"));
    let test_lib = "androidTest {\n  app :projects.core.data\n  namespace \"org.example.bench\"\n}\n";
    assert!(errors(ROOT, &[("feature/home", test_lib)]).contains("can only test an androidApplication"));
    let test_self = "androidTest {\n  app :projects.feature.home\n  namespace \"org.example.bench\"\n}\n";
    assert!(errors(ROOT, &[("feature/home", test_self)]).contains("cannot test itself"));
}

#[test]
fn git_fields_and_debug_keys_must_be_unambiguous() {
    for invalid in ["git :branch, short 8", "git :revision, short 3", "git :revision, short 41"] {
        let app = APP.replace("LIMIT: 5", &format!("REF: {{ {invalid} }}"));
        assert!(errors(ROOT, &[("app", &app)]).contains("short requires"));
    }
    let app = APP.replace("LIMIT: 5", "REF: { git :tag }");
    assert!(!errors(ROOT, &[("app", &app)]).is_empty());
    let app = APP.replace("versionCode 3", r#"debugKeystore "a"
  signing [debug: { storeFile "b", storePassword { env "S" }, keyAlias "x", keyPassword { env "K" } }]"#);
    assert!(errors(ROOT, &[("app", &app)]).contains("both define the debug key"));
}

#[test]
fn root_module_and_publishing_metadata_evaluate_cleanly() {
    let root_app = r#"project {
  name "solo-app"
  tools { kotlin "2.3.0" }
  defaults [Module { java 17 }]
}

androidApplication {
  applicationId "com.example.solo"
  namespace "com.example.solo"
  compileSdk 36
  minSdk 24
}
"#;
    let s = Sources::parse(Path::new("."), root_app.into(), None, vec![]).unwrap();
    assert_eq!(s.find(":"), Some(0));
    assert_eq!(s.find("."), Some(0));
    let p = Evaluated::new(&s).project().unwrap();
    assert_eq!(p.modules.len(), 1);
    let m = p.module(":").unwrap();
    assert_eq!(m.kind, ModuleKind::AndroidApplication);
    assert_eq!(m.dir, "");
    assert_eq!(m.java, 17);
    assert_eq!(m.kotlin.module_name.as_deref(), Some("solo-app"));

    // Root JVM library + submodule depending on root via `:projects` + publishing coordinates.
    let root_lib = r#"project {
  name "core-kit"
  tools { kotlin "2.3.0" }
  defaults [Module { publishing { group "com.example.kit", version "1.2.3" } }]
}

jvmLibrary {
  java 17
  publishing { artifact "core-root" }
}
"#;
    let sub = "jvmLibrary {\n  java 17\n  dependencies { api [:projects] }\n}\n";
    let s = Sources::parse(Path::new("."), root_lib.into(), None, vec![("extra".into(), sub.into())]).unwrap();
    let p = Evaluated::new(&s).project().unwrap();
    assert_eq!(p.modules.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(), [":", ":extra"]);
    let pub_root = p.publishing(":").unwrap();
    assert_eq!(pub_root.group.as_deref(), Some("com.example.kit"));
    assert_eq!(pub_root.artifact.as_deref(), Some("core-root"));
    assert_eq!(pub_root.version.as_deref(), Some("1.2.3"));
    let pub_sub = p.publishing(":extra").unwrap();
    assert_eq!(pub_sub.group.as_deref(), Some("com.example.kit"));
    assert_eq!(pub_sub.artifact, None);
    assert_eq!(pub_sub.version.as_deref(), Some("1.2.3"));
    assert!(p.module(":extra").unwrap().dependencies.iter().any(|d| d.on == On::Module(":".into())));

    // A third top-level block or duplicate project block in root tandoor.xdl is rejected.
    let too_many = format!("{root_app}\njvmLibrary {{}}\n");
    let s = Sources::parse(Path::new("."), too_many, None, vec![]).unwrap();
    let errs: String = Evaluated::new(&s).project().unwrap_err().iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n");
    assert!(errs.contains("multiple top-level bodies"), "{errs}");

    let dup_proj = "project { name \"a\", tools { kotlin \"2.3.0\" } }\nproject { name \"b\", tools { kotlin \"2.3.0\" } }\n";
    let s = Sources::parse(Path::new("."), dup_proj.into(), None, vec![]).unwrap();
    let errs: String = Evaluated::new(&s).project().unwrap_err().iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n");
    assert!(errs.contains("a project stands in the folder at the top only"), "{errs}");

    // Invalid publishing coordinates are rejected.
    let bad_pub = "project { name \"bad\", tools { kotlin \"2.3.0\" } }\njvmLibrary { publishing { group \"bad..group\", version \"1/2\" } }\n";
    let s = Sources::parse(Path::new("."), bad_pub.into(), None, vec![]).unwrap();
    let errs: String = Evaluated::new(&s).project().unwrap_err().iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n");
    assert!(errs.contains("invalid publishing group") && errs.contains("invalid publishing version"), "{errs}");
}

#[test]
fn metadata_rules_for_libraries() {
    let with = |r: &str| ROOT.replace("  tools {", &format!("  metadataRules [{r}]\n  tools {{"));
    let all = with(r#"{ module "com.old:lib", variants ["runtime"], addDependency [:libs.okhttp, "a:b:1"], removeDependency ["c:d", "e"], addCapability ["x:y"] }, { module "f.*", alignGroup "f" }"#);
    let r = Evaluated::new(&sources_with(&all, &[]).unwrap()).project().unwrap().metadata_rules;
    assert_eq!(r.len(), 2);
    assert_eq!((r[0].module.as_str(), &r[0].variants[..], &r[0].remove[..]), ("com.old:lib", &["runtime".to_string()][..], &["c:d".to_string(), "e".into()][..]));
    assert_eq!(r[0].add.iter().map(|l| l.to_string()).collect::<Vec<_>>(), ["com.squareup.okhttp3:okhttp:4.12.0", "a:b:1"]);
    assert_eq!((&r[0].capabilities[..], &r[0].align), (&[("x".to_string(), "y".to_string())][..], &None));
    assert_eq!((r[1].module.as_str(), r[1].align.as_deref()), ("f.*", Some("f")));
    for (bad, says) in [
        (r#"{ module "a:b" }"#, "changes nothing"),
        (r#"{ module "a:b:1:x", removeDependency ["c"] }"#, "is not a library"),
        (r#"{ module "a:b", addDependency ["c:d"] }"#, "needs its version"),
        (r#"{ module "a:b", addDependency [:projects.core.data] }"#, "needs its version"),
        (r#"{ module "a:b", removeDependency ["c:d:1"] }"#, "is not a dependency to remove"),
        (r#"{ module "a:b", addCapability ["c:d:1"] }"#, "is not a capability"),
        (r#"{ module "a:b:1", alignGroup "x" }"#, "cannot name one"),
        (r#"{ module "a:b", variants ["runtime"], alignGroup "x" }"#, "for whole libraries"),
        (r#"{ removeDependency ["c"] }"#, "module"),
    ] {
        let e = errors(&with(bad), &[]);
        assert!(e.contains(says), "{bad}: {e}");
    }
}

#[test]
fn kapt_javac_options_refuse_paths_and_invalid_values() {
    for (key, value) in [
        ("-processorpath", "hidden.jar"), ("--source", "17"), ("-d", "../outside"),
        ("-parameters", "true"), ("-encoding", "UTF-16"), ("-Xplugin:custom", ""), ("-J-Duser.timezone=UTC", ""), ("-Xmaxerrs", "-1"),
        ("-Xmaxwarns", "2147483648"), ("-Xmaxerrs", ""), ("-Xmaxerrs", "1 -proc:none"),
    ] {
        let text = format!(r#"jvmLibrary {{ kotlin {{ kapt {{ javacOptions ["{key}": "{value}"] }} }} }}"#);
        let e = errors(ROOT, &[("core/model-types", &text)]);
        assert!(e.contains("unsupported kapt javacOptions"), "{key}: {value}: {e}");
    }
}

#[test]
fn tools_for_the_sources() {
    let model = |tools: &str| format!("jvmLibrary {{\n  java 17\n  {tools}\n}}\n");
    // Values for all who use a tool stand in one place; a module turns it on.
    let root = ROOT.replace("    // Every Android module.", r#"    Ktlint { version "1.7.1", ruleSets ["io.nlopez.compose.rules:ktlint:0.4.27"], editorConfig "config/.editorconfig" },
    Detekt { version "1.23.8", config ["config/detekt.yml"], buildUponDefaultConfig true },
    // Every Android module."#);
    let text = model(r#"ktlint { baseline "ktlint.xml", exclude ["**/generated/**"] }
  detekt { plugins ["io.gitlab.arturbosch.detekt:detekt-formatting:1.23.8"], sources ["src/main/kotlin"], allRules true, typeResolution true, autoCorrect true }"#);
    let p = Evaluated::new(&sources_with(&root, &[("core/model-types", &text)]).unwrap()).project().unwrap();
    let m = p.module(":core:model-types").unwrap();
    let k = m.features.ktlint.as_ref().unwrap();
    assert_eq!((k.version.as_str(), k.scripts, k.baseline.as_deref(), k.editor_config.as_deref()), ("1.7.1", true, Some("ktlint.xml"), Some("config/.editorconfig")));
    assert_eq!(k.rule_sets.iter().map(|l| l.to_string()).collect::<Vec<_>>(), ["io.nlopez.compose.rules:ktlint:0.4.27"]);
    assert_eq!(k.files, Chosen { sources: None, include: vec![], exclude: vec!["**/generated/**".into()] });
    let d = m.features.detekt.as_ref().unwrap();
    assert_eq!((d.version.as_str(), d.build_upon_default, d.all_rules, d.disable_defaults, &d.config[..]), ("1.23.8", true, true, false, &["config/detekt.yml".to_string()][..]));
    assert!(d.type_resolution && d.auto_correct && d.classpath.is_empty());
    assert_eq!((d.plugins.len(), &d.files.sources), (1, &Some(vec!["src/main/kotlin".to_string()])));
    // Neither those who do not ask for them, nor the tests as a module of their own, have the tools. No library comes with them.
    assert!(p.modules.iter().filter(|m| m.path != ":core:model-types").all(|m| m.features.ktlint.is_none() && m.features.detekt.is_none()));
    assert!(m.unit_tests().features.ktlint.is_none() && m.test_fixtures().features.detekt.is_none());
    assert!(!m.dependencies.iter().any(|d| matches!(&d.on, On::Library(l) if l.group.contains("detekt") || l.group.contains("nlopez"))));
    for (bad, says) in [
        ("ktlint {}", "version"),
        (r#"ktlint { version "0.50.0" }"#, "use a version 1.x of ktlint"),
        (r#"detekt { version "2.0.0-alpha.1" }"#, "use a version 1.x of detekt"),
        (r#"detekt { version "1.23.8", plugins [:projects.core.data] }"#, "libraries with their versions"),
        (r#"ktlint { version "1.8.0", ruleSets ["a:b"] }"#, "libraries with their versions"),
    ] {
        let e = errors(ROOT, &[("core/model-types", &model(bad))]);
        assert!(e.contains(says), "{bad}: {e}");
    }
}

const SPLIT_ROOT: &str = "project {\n  name \"split\"\n  tools { kotlin \"2.3.0\" }\n  defaults [Android { compileSdk 36, minSdk 24 }]\n}\n";
const SPLIT_APP: &str = "androidApplication {\n  applicationId \"a.b\"\n  dynamicFeatures [:projects.maps, :projects.camera]\n  assetPacks [:projects.levels]\n  namespace \"a.b\"\n}\n";
const LEVELS: &str = "assetPack {\n  packName \"levels\"\n  deliveryType \"on-demand\"\n}\n";

fn part(name: &str, more: &str) -> String {
    format!("dynamicFeature {{\n  namespace \"a.b.{name}\"\n  {more}\n  dependencies {{ implementation [:projects.app] }}\n}}\n")
}

/// An app with two features, a pack and a library, with some files changed.
fn split(change: &[(&str, &str)]) -> Result<Project, String> {
    let (maps, camera) = (part("maps", "keepRules [\"maps.pro\"]"), part("camera", ""));
    let mut files = vec![("app", SPLIT_APP), ("maps", maps.as_str()), ("camera", &camera), ("levels", LEVELS), ("lib", "androidLibrary { namespace \"a.lib\" }")];
    for (dir, text) in change {
        files.retain(|f| f.0 != *dir);
        files.push((dir, text));
    }
    let say = |l: Vec<tandoor_xdl::diag::Diag>| l.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n");
    let s = Sources::parse(Path::new("."), SPLIT_ROOT.into(), Some(CATALOG), files.into_iter().filter(|f| !f.1.is_empty()).map(|(d, t)| (d.into(), t.into())).collect()).map_err(say)?;
    let p = Evaluated::new(&s).project().map_err(say);
    p
}

#[test]
fn an_app_has_dynamic_features_and_asset_packs() {
    let p = split(&[]).unwrap();
    let app = p.module(":app").unwrap();
    let a = app.android.as_ref().unwrap();
    assert_eq!((a.dynamic_features.as_slice(), a.asset_packs.as_slice()), (&[":maps".to_string(), ":camera".into()][..], &[":levels".to_string()][..]), "in the order of the file");
    let maps = p.module(":maps").unwrap();
    assert!(maps.is_feature() && !app.is_feature() && !maps.is_asset_pack() && maps.feature_name() == "maps");
    let m = maps.android.as_ref().unwrap();
    assert_eq!((m.min_sdk, m.keep_rules.as_slice()), (24, &[KeepRules::File("maps.pro".into())][..]));
    let levels = p.module(":levels").unwrap();
    assert!(levels.is_asset_pack() && levels.android.is_none() && levels.dependencies.is_empty());
    assert_eq!(levels.features.asset_pack, Some(AssetPack { name: "levels".into(), delivery: "on-demand".into() }));
    for time in ["install-time", "fast-follow"] {
        assert_eq!(split(&[("levels", &LEVELS.replace("on-demand", time))]).unwrap().module(":levels").unwrap().features.asset_pack.as_ref().unwrap().delivery, time);
    }
    // A pack that no app has yet does no harm.
    split(&[("app", &SPLIT_APP.replace("  assetPacks [:projects.levels]\n", ""))]).unwrap();
}

#[test]
fn features_and_packs_must_fit_their_app() {
    let bad = |change: &[(&str, &str)], words: &[&str]| {
        let e = split(change).expect_err(words[0]);
        for w in words { assert!(e.contains(w), "{w}: {e}"); }
    };
    bad(&[("levels", &LEVELS.replace("on-demand", "later"))], &["levels/tandoor.xdl:3", "fast-follow"]);
    bad(&[("levels", &LEVELS.replace("\"levels\"", "\"1-levels\""))], &["levels/tandoor.xdl:2", "'1-levels' cannot be the name of an asset pack"]);
    bad(&[("levels", "assetPack { packName \"levels\" }")], &["deliveryType"]);
    bad(&[("app", &SPLIT_APP.replace(":projects.maps, ", ""))], &["maps/tandoor.xdl", "no app has :maps in its `dynamicFeatures`"]);
    bad(&[("app2", &SPLIT_APP.replace("assetPacks", "// "))], &[":maps is in the `dynamicFeatures` of more than one app"]);
    bad(&[("app", &SPLIT_APP.replace(":projects.maps,", ":projects.maps, :projects.lib,"))], &[":lib is in `dynamicFeatures` of :app and is not a dynamicFeature"]);
    bad(&[("app", &SPLIT_APP.replace(":projects.levels", ":projects.lib"))], &[":lib is in `assetPacks` of :app and is not an assetPack"]);
    bad(&[("app", &SPLIT_APP.replace(":projects.maps,", ":projects.maps, :projects.maps,"))], &["twice"]);
    bad(&[("maps", "dynamicFeature { namespace \"a.b.maps\" }")], &[":maps does not depend on its app :app", "implementation [:projects.app]"]);
    bad(&[("maps", &part("maps", "minSdk 21"))], &[":maps has minSdk 21, and its app :app has 24"]);
    bad(&[("maps", &part("maps", "").replace(":projects.app]", ":projects.app, :projects.camera]"))], &[":camera is a dynamic feature; Tandoor does not support one that depends on another"]);
    bad(&[("lib", "androidLibrary {\n  namespace \"a.lib\"\n  dependencies { api [:projects.camera] }\n}")], &["lib/tandoor.xdl:3", ":camera is a dynamic feature; no module can depend on it"]);
    bad(&[("lib", "androidLibrary {\n  namespace \"a.lib\"\n  dependencies { api [:projects.levels] }\n}")], &["lib/tandoor.xdl:3", ":levels is an asset pack"]);
    bad(&[("levels", &LEVELS.replace("\"levels\"", "\"maps\""))], &[":maps and :levels would both be 'maps' in the bundle of :app"]);
    bad(&[("levels", &LEVELS.replace("\"levels\"", "\"base\""))], &["'base'"]);
}

#[test]
fn compiler_plugins_are_ordered_tools_shared_with_tests() {
    let data = r#"androidLibrary {
  namespace "org.example.data"
  compilerPlugins [
    { id "my.example", dep :libs.hilt.compiler, options ["annotation=One", "annotation=Two", "mode=a=b"] },
    { id "local", jar "../plugins/local.jar", options ["on=true"], outputs ["reportDir"] },
  ]
}"#;
    let s = sources_with(ROOT, &[("core/data", data)]).unwrap();
    let p = Evaluated::new(&s).project().unwrap();
    let m = p.module(":core:data").unwrap();
    let plugins = &m.features.compiler_plugins;
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[0].dep.as_ref().unwrap().to_string(), "com.google.dagger:hilt-compiler:2.59");
    assert_eq!(plugins[0].options, ["annotation=One", "annotation=Two", "mode=a=b"]);
    assert_eq!(plugins[1].jar.as_deref(), Some("../plugins/local.jar"));
    let folder = std::path::Path::new("/out/plugins");
    assert_eq!((&plugins[0].outputs, plugins[0].told(folder)), (&None, (plugins[0].options.clone(), vec![])));
    assert_eq!(plugins[1].told(folder), (vec!["on=true".into(), "reportDir=/out/plugins/local/reportDir".into()], vec![folder.join("local/reportDir")]));
    assert_eq!(&m.unit_tests().features.compiler_plugins, plugins);
    assert_eq!(&m.test_fixtures().features.compiler_plugins, plugins);
    assert!(p.module(":app").unwrap().features.compiler_plugins.is_empty());
}

#[test]
fn compiler_plugins_require_unambiguous_inputs() {
    for (declaration, why) in [
        (r#"{ id "x" }"#, "exactly one"),
        (r#"{ id "x", dep "a:b:1", jar "x.jar" }"#, "exactly one"),
        (r#"{ id "x", dep "a:b" }"#, "needs a version"),
        (r#"{ id "x", jar "/tmp/plugin.jar" }"#, "relative .jar"),
        (r#"{ id "x", jar "plugin.zip" }"#, "relative .jar"),
        (r#"{ id "x:y", jar "x.jar" }"#, "invalid compiler plugin id"),
        (r#"{ id "x", jar "x.jar" }, { id "x", dep "a:b:1" }"#, "occurs twice"),
        (r#"{ id "x", jar "x.jar", options ["flag"] }"#, "name=value"),
        (r#"{ id "org.jetbrains.kotlin.kapt3", jar "x.jar" }"#, "built-in"),
        (r#"{ id "x", jar "x.jar", outputs ["../dir"] }"#, "invalid name"),
        (r#"{ id "x", jar "x.jar", outputs [".."] }"#, "invalid name"),
        (r#"{ id "x", jar "x.jar", outputs ["dir", "dir"] }"#, "given twice"),
        (r#"{ id "x", jar "x.jar", options ["dir=/tmp"], outputs ["dir"] }"#, "given twice"),
    ] {
        let text = format!("jvmLibrary {{ compilerPlugins [{declaration}] }}");
        let err = errors(ROOT, &[("core/model-types", &text)]);
        assert!(err.contains(why), "{declaration}: expected {why}, got {err}");
    }
}
