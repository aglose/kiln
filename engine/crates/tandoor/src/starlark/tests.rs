use super::*;
use serde_json::Value;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(files::unique());
        fs::create_dir(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parse(args: &str) -> Res<Options> {
    options(
        &args
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>(),
    )
}

#[test]
fn explicit_inputs_only() {
    for args in [
        "--bazel //pkg:target",
        "--buck2 //pkg:target --output dest --dry-run",
        "--bazel //:app --buck2 //:app --dry-run",
        "--bazel //:app --accept-gaps --dry-run",
        "--buck2 //a/../b:bad --dry-run",
        "--bazel //:x)+deps(//:other --dry-run",
        "--bazel //:x --dry-run --maven //:foo=g:a:+",
        "--buck2 //:x --dry-run --maven //:x=g:a:1",
    ] {
        assert!(parse(args).is_err(), "{args}");
    }
}

#[test]
fn no_overwrites_or_paths_inside_the_workspace() {
    let tmp = Temp::new();
    let root = tmp.0.join("src");
    fs::create_dir(&root).unwrap();
    assert!(destination(&root, Path::new("dest")).is_err());
    assert!(destination(&root, &tmp.0).is_err());
    let alias = tmp.0.join("link");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert!(destination(&root, &alias.join("dest")).is_err());
    assert_eq!(
        destination(&root, Path::new("../dest")).unwrap(),
        tmp.0.join("dest")
    );
}

#[test]
fn bazel_selects_files_and_preserves_exported_and_runtime_edges() {
    let tmp = Temp::new();
    fs::write(tmp.0.join("Demo.kt"), "class Demo").unwrap();
    let rule = |name: &str, attrs: Value| json!({"target":{"rule":{"name":name,"ruleClass":"kt_jvm_library","attribute":attrs}}});
    let mut data = json!({"results":[
        rule("//:demo",json!([
            {"name":"srcs","type":"LABEL_LIST","stringListValue":["//:Demo.kt"],"explicitlySpecified":true},
            {"name":"exports","type":"LABEL_LIST","stringListValue":["//api:api"],"explicitlySpecified":true},
            {"name":"runtime_deps","type":"LABEL_LIST","stringListValue":["@m//:lib"],"explicitlySpecified":true},
            {"name":"generator_name","type":"STRING","stringValue":"demo","explicitlySpecified":true}
        ])),
        rule("//api:api",json!([])),
        {"target":{"sourceFile":{"name":"//:Demo.kt"}}}
    ]});
    let opt = parse("--bazel //:demo --dry-run --maven @m//:lib=g:a:1").unwrap();
    let make = |v: Value| convert::plan(&tmp.0, &query::bazel(v).unwrap(), &opt, None);
    let plan = make(data.clone()).unwrap();
    assert_eq!(plan.sources.len(), 1);
    assert!(plan.xdl["demo/tandoor.xdl"].contains("api [:projects.api]"));
    assert!(plan.xdl["demo/tandoor.xdl"].contains("runtimeOnly [\"g:a:1\"]"));
    data["results"][2] = json!({"target":{"generatedFile":{"name":"//:Demo.kt"}}});
    assert!(make(data).is_err());
}

#[test]
fn buck_rejects_foreign_generated_and_ambiguous_sources() {
    let tmp = Temp::new();
    fs::write(tmp.0.join("A.java"), "class A {}").unwrap();
    std::os::unix::fs::symlink("A.java", tmp.0.join("Link.java")).unwrap();
    let opt = parse("--buck2 //:lib --dry-run").unwrap();
    let plan = |data| convert::plan(&tmp.0, &query::buck(data, "app").unwrap(), &opt, None);
    let rule = |s: &str| json!({"buck.type":"java_library","srcs":[s]});
    for value in [
        "other///A.java",
        "app//:gen (cfg)",
        "app///../A.java",
        "app///Link.java",
        "app///X.jar",
    ] {
        assert!(
            plan(json!({"app//:lib (a)":rule(value)})).is_err(),
            "{value}"
        );
    }
    let r = rule("app///A.java");
    assert!(plan(json!({"app//:lib (a)":r})).is_ok());
    assert!(plan(json!({"app//:lib (a)":r,"app//:lib (b)":r})).is_ok());
    assert!(plan(json!({"app//:lib (a)":r,"app//:lib (b)":rule("app///B.java")})).is_err());
}

#[test]
fn buck_resolves_local_dependencies_and_rejects_collisions() {
    let opt = parse("--buck2 //:demo --dry-run").unwrap();
    let mut data = json!({
        "cell//:demo (cfg)":{"buck.type":"kotlin_library","deps":["cell//:a-b (cfg)"]},
        "cell//:a-b (cfg)":{"buck.type":"java_library"},
        "cell//:a_b (cfg)":{"buck.type":"java_library"},
        "cell//:unused (cfg)":{"buck.type":"genrule"}
    });
    let plan = |v| convert::plan(Path::new("."), &query::buck(v, "cell").unwrap(), &opt, None);
    let p = plan(data.clone()).unwrap();
    assert_eq!(p.modules.len(), 2);
    assert!(p.xdl["demo/tandoor.xdl"].contains("implementation [:projects.a_b]"));
    data["cell//:demo (cfg)"]["deps"] = json!(["cell//:a-b (cfg)", "cell//:a_b (cfg)"]);
    assert!(plan(data).is_err());
}

/// A Bazel graph in the format of `cquery --output=jsonproto`, from rules and the files that they name.
fn bazel(rules: Value) -> query::Graph {
    let mut results = vec![];
    for (name, attrs) in rules.as_object().unwrap() {
        let mut list = vec![];
        for (key, v) in attrs.as_object().unwrap() {
            let (kind, field) = match v {
                Value::Array(_) => ("STRING_LIST", "stringListValue"),
                Value::Bool(_) => ("BOOLEAN", "booleanValue"),
                Value::Object(_) => ("STRING_DICT", "stringDictValue"),
                _ => ("STRING", "stringValue"),
            };
            for file in v
                .as_array()
                .into_iter()
                .flatten()
                .filter(|_| matches!(key.as_str(), "srcs" | "resources"))
            {
                results.push(json!({"target":{"sourceFile":{"name":file}}}));
            }
            let v = if v.is_object() { json!([]) } else { v.clone() };
            list.push(json!({"name":key,"type":kind,field:v,"explicitlySpecified":true}));
        }
        results.push(json!({"target":{"rule":{"name":name,"ruleClass":attrs["kind"],"attribute":list.into_iter().filter(|a| a["name"] != "kind").collect::<Vec<_>>()}}}));
    }
    query::bazel(json!({"results": results})).unwrap()
}

fn workspace(files: &[&str]) -> Temp {
    let tmp = Temp::new();
    for f in files {
        files::write(&tmp.0.join(f), b"").unwrap();
    }
    tmp
}

#[test]
fn bazel_libraries_from_maven_need_no_mapping_and_keep_their_versions() {
    let tmp = Temp::new();
    let opt = parse("--bazel //:lib --dry-run").unwrap();
    let jar = |c: &str, deps: &[&str]| json!({"kind":"jvm_import","deps":deps,"tags":[format!("maven_coordinates={c}"),"maven_repository=https://repo1.maven.org/maven2"]});
    let g = bazel(json!({
        "//:lib": {"kind":"java_library","deps":["//third:guava"],"exports":["@tools//:wrapper"]},
        "//third:guava": {"kind":"alias","actual":"@maven//:guava"},
        "@tools//:wrapper": {"kind":"java_library","exports":["@maven//:truth"],"runtime_deps":["@maven//:run"]},
        "@maven//:guava": jar("com.google.guava:guava:33.0", &["@maven//:failure"]),
        "@maven//:failure": jar("com.google.guava:failureaccess:1.0.2", &[]),
        "@maven//:truth": jar("com.google.truth:truth:1.4", &[]),
        "@maven//:run": jar("a:run:1", &[]),
    }));
    let p = convert::plan(&tmp.0, &g, &opt, Some(11)).unwrap();
    let lib = &p.xdl["lib/tandoor.xdl"];
    assert!(
        lib.contains("java 11") && lib.contains("addStdlib false"),
        "{lib}"
    );
    assert!(
        lib.contains("com.google.guava:guava:33.0") && lib.contains("com.google.truth:truth:1.4"),
        "{lib}"
    );
    let (compile, run) = lib.split_once("runtimeOnly").unwrap();
    assert!(run.contains("a:run:1") && !compile.contains("a:run:1"));
    // What the graph has below guava counts, whatever its POM says.
    assert!(compile.contains("failureaccess") && compile.contains("transitive false"));
    assert!(p.xdl["tandoor.xdl"].contains("com.google.guava:failureaccess:1.0.2"));
}

#[test]
fn processors_built_in_the_workspace_become_modules() {
    let tmp = workspace(&["p/P.java", "A.java", "B.kt"]);
    let opt = parse("--bazel //:lib --dry-run").unwrap();
    let rules = |src: &str| {
        bazel(json!({
            "//:lib": {"kind":"java_library","srcs":[src],"deps":["//:api"]},
            "//:api": {"kind":"java_library","exported_plugins":["//p:proc", "//:check"]},
            "//p:proc": {"kind":"java_plugin","srcs":["//p:P.java"],"processor_class":"p.P"},
            "//:check": {"kind":"java_plugin"},
        }))
    };
    let p = convert::plan(&tmp.0, &rules("//:A.java"), &opt, None).unwrap();
    assert!(p.xdl["lib/tandoor.xdl"].contains("annotationProcessor [:projects.p.proc]"));
    let service =
        "p/proc/src/main/resources/META-INF/services/javax.annotation.processing.Processor";
    assert_eq!(p.generated[Path::new(service)], "p.P\n");
    assert!(p.notes.iter().any(|n| n.starts_with("//:check")));
    assert!(convert::plan(&tmp.0, &rules("//:B.kt"), &opt, None).is_err());
}

#[test]
fn compiler_flags_are_mapped_reported_or_refused() {
    let tmp = Temp::new();
    let make = |args: &str, flags: &[&str]| {
        let g = bazel(json!({"//:lib": {"kind":"java_library","javacopts":flags,"env":{}}}));
        convert::plan(&tmp.0, &g, &parse(args).unwrap(), Some(21))
    };
    let p = make(
        "--bazel //:lib --dry-run",
        &["-source 8 -target 8", "-Xlint:all", "-Akey=v"],
    )
    .unwrap();
    let lib = &p.xdl["lib/tandoor.xdl"];
    assert!(
        lib.contains("java 8") && lib.contains("\"key\": \"v\""),
        "{lib}"
    );
    assert!(p.notes.iter().any(|n| n.contains("-Xlint:all")));
    let p = make(
        "--bazel //:lib --dry-run --java 17",
        &["-source 8 -target 8"],
    )
    .unwrap();
    assert!(p.xdl["lib/tandoor.xdl"].contains("java 17"));
    assert!(p.notes.iter().any(|n| n.contains("instead of 8")));
    assert!(make(
        "--bazel //:lib --dry-run",
        &["--add-exports=a/b=ALL-UNNAMED"]
    )
    .is_err());
    // The last one of each counts, and quotes are removed.
    let p = make(
        "--bazel //:lib --dry-run",
        &["--release 11", "--release 8", "-Am='a b'"],
    )
    .unwrap();
    let lib = &p.xdl["lib/tandoor.xdl"];
    assert!(
        lib.contains("java 8") && lib.contains("\"m\": \"a b\""),
        "{lib}"
    );
    for bad in ["-source 8", "-Am='a", "-Xplugin:x"] {
        assert!(make("--bazel //:lib --dry-run", &[bad]).is_err(), "{bad}");
    }
}

#[test]
fn flags_of_the_workspace_come_from_the_compile_action() {
    let action = |id: u32, target: u32, flags: &[&str]| {
        let mut words = vec!["java", "--javacopts"];
        words.extend(flags);
        words.extend(["--", "--processors", "p.P", "--other"]);
        json!({"configurationId":id,"targetId":target,"arguments":words})
    };
    let mut data = json!({
        "configuration":[{"id":1,"isTool":true},{"id":2}],
        "targets":[{"id":7,"label":"//:lib"}],
        "actions":[action(1, 7, &["-source","25"]),
            action(2, 7, &["-source","11","-target","11","-parameters","-Xmaxwarns","-1","--should-stop=ifError=FLOW","-Xep:A:OFF","-source","17","-target","17","-Ak=v"])]
    });
    let tmp = Temp::new();
    let run = |data: &Value, args: &str, plugin: &str| {
        let javac = query::javac(data)?;
        let level = query::level(&javac, "//:lib");
        assert_eq!(level, Some(11));
        let g = bazel(json!({
            "//:lib": {"kind":"java_library","plugins":[plugin]},
            "//:p": {"kind":"java_plugin","processor_class":"p.P"},
            "//:q": {"kind":"java_plugin","processor_class":"p.Q"},
        }))
        .with_javac(javac);
        convert::plan(&tmp.0, &g, &parse(args).unwrap(), level)
    };
    let make = |data: &Value, args: &str| run(data, args, "//:p");
    let lib = make(&data, "--bazel //:lib --dry-run").unwrap().xdl["lib/tandoor.xdl"].clone();
    assert!(
        lib.contains("java 17") && lib.contains("\"k\": \"v\""),
        "{lib}"
    );
    // Another processor comes from --plugin.
    assert!(run(&data, "--bazel //:lib --dry-run", "//:q").is_err());
    // --java only raises.
    assert!(make(&data, "--bazel //:lib --dry-run --java 11")
        .unwrap()
        .xdl["lib/tandoor.xdl"]
        .contains("java 17"));
    data["actions"][1] = action(2, 7, &["-source", "11", "--add-exports=a/b=ALL-UNNAMED"]);
    assert!(make(&data, "--bazel //:lib --dry-run").is_err());
    for args in [
        Value::Null,
        json!([]),
        json!(["javac", "@params"]),
        json!(["--javacopts", "-Ak=v"]),
    ] {
        data["actions"][1]["arguments"] = args;
        assert!(query::javac(&data).unwrap_err().contains("//:lib"));
    }
}

#[test]
fn resources_go_where_bazel_puts_them() {
    let tmp = workspace(&[
        "a/src/main/resources/x/r.txt",
        "java/com/r.txt",
        "plain/r.txt",
        "java/x/src/r.txt",
        "plain/.r",
        "k/src/main/kotlin/y.txt",
    ]);
    let opt = parse("--bazel //:lib --dry-run").unwrap();
    let make = |kind: &str, file: &str, strip: &str| {
        let g = bazel(
            json!({"//:lib": {"kind":kind,"resources":[file],"resource_strip_prefix":strip}}),
        );
        convert::plan(&tmp.0, &g, &opt, None)
            .map(|p| p.sources.keys().next().unwrap().display().to_string())
    };
    for (file, strip, want) in [
        ("//a:src/main/resources/x/r.txt", "", "x/r.txt"),
        ("//java/com:r.txt", "", "com/r.txt"),
        ("//plain:r.txt", "", "plain/r.txt"),
        ("//plain:r.txt", "plain", "r.txt"),
    ] {
        assert_eq!(
            make("java_library", file, strip).unwrap(),
            format!("lib/src/main/resources/{want}")
        );
    }
    assert!(make("java_library", "//java/x:src/r.txt", "").is_err());
    assert!(make("java_library", "//plain:r.txt", "other").is_err());
    assert!(make("java_library", "//plain:.r", "").is_err());
    // rules_kotlin does not know a plain `java` folder.
    for (file, want) in [
        ("//java/com:r.txt", "java/com/r.txt"),
        ("//a:src/main/resources/x/r.txt", "x/r.txt"),
        ("//k:src/main/kotlin/y.txt", "y.txt"),
    ] {
        assert_eq!(
            make("kt_jvm_library", file, "").unwrap(),
            format!("lib/src/main/resources/{want}")
        );
    }
}

#[test]
fn a_bazel_test_runs_the_class_that_bazel_starts() {
    let tmp = workspace(&["K.kt"]);
    for (file, text) in [
        ("ATest.java", "package p.q;\nclass ATest {}"),
        (
            "BTest.java",
            "@RunWith(org.junit.runners.JUnit4.class) class BTest {}",
        ),
        ("E.java", "@RunWith(Enclosed.class) class E {}"),
        (
            "F.java",
            "@org.junit.runner.RunWith \n (Enclosed.class) class F {}",
        ),
        (
            "S.java",
            "import x;\n@RunWith(Suite.class) @SuiteClasses({ATest.class}) class S {}",
        ),
    ] {
        fs::write(tmp.0.join(file), text).unwrap();
    }
    let make = |name: &str, more: Value| {
        let mut test = json!({"kind":"java_test","deps":["//:lib"],
            "srcs":["//:ATest.java","//:BTest.java","//:S.java"]});
        test.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let g = bazel(json!({"//:lib": {"kind":"java_library"}, name: test}));
        let opt = parse(&format!(
            "--bazel //:lib --test-target {name} --dry-run --kotlin 2.4.0"
        ))
        .unwrap();
        convert::plan(&tmp.0, &g, &opt, None).map(|p| p.xdl["lib/tandoor.xdl"].clone())
    };
    let lib = make(
        "//:t/a",
        json!({"test_class":"p.q.ATest","jvm_flags":["-Da=b '-Dc=d e'", "-Dr=\"\\d+\\\\\""]}),
    )
    .unwrap();
    assert!(
        lib.contains("includeClasses [\"p/q/ATest.class\"]")
            && lib.contains(r#""-Da=b", "-Dc=d e", "-Dr=\\d+\\""#),
        "{lib}"
    );
    // Without `test_class`, the source with the name of the target.
    assert!(make("//:x/BTest", json!({}))
        .unwrap()
        .contains("includeClasses [\"BTest.class\"]"));
    for (name, more) in [
        ("//:t", json!({})),
        ("//:t", json!({"test_class":"other.AllTests"})),
        ("//:t", json!({"test_class":"S"})),
        ("//:E", json!({"srcs":["//:E.java"]})),
        ("//:F", json!({"srcs":["//:F.java"]})),
        ("//:BTest", json!({"jvm_flags":["-Da=$$HOME"]})),
        ("//:BTest", json!({"use_testrunner":false})),
        ("//:BTest", json!({"jvm_flags":["-Da=$(location //:x)"]})),
    ] {
        assert!(make(name, more.clone()).is_err(), "{name} {more}");
    }
    // Kotlin that only a test needs does not reach the library.
    let lib = make("//:K", json!({"kind":"kt_jvm_test","srcs":["//:K.kt"]})).unwrap();
    assert!(
        lib.contains("addStdlib false") && lib.contains("kotlin-stdlib:2.4.0"),
        "{lib}"
    );
}

#[test]
fn compile_only_replaced_and_mapped_libraries_keep_their_meaning() {
    let tmp = Temp::new();
    let jar = |c: &str, more: Value| {
        let mut r = json!({"kind":"jvm_import","tags":[format!("maven_coordinates={c}"),"maven_repository=https://repo1.maven.org/maven2"]});
        r.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        r
    };
    let rules = json!({
        "//:lib": {"kind":"java_library","deps":["@m//:servlet","@m//:http","//:nl"]},
        "//:nl": {"kind":"java_library","neverlink":true},
        "//:codec": {"kind":"java_library"},
        "@m//:servlet": jar("s:servlet:1", json!({"neverlink":true})),
        "@m//:http": jar("h:http:2", json!({"deps":["//:codec"]})),
        "@m//:other": jar("h:http:2", json!({})),
    });
    let make = |rules: &Value, args: &str| {
        convert::plan(
            &tmp.0,
            &bazel(rules.clone()),
            &parse(&format!("--bazel //:lib --dry-run {args}")).unwrap(),
            None,
        )
    };
    let p = make(&rules, "").unwrap();
    let lib = &p.xdl["lib/tandoor.xdl"];
    let (api, only) = lib.split_once("compileOnlyApi").unwrap();
    assert!(
        only.contains("s:servlet:1") && only.contains(":projects.nl"),
        "{lib}"
    );
    // The workspace replaces a library below another one.
    assert!(
        api.contains("h:http:2") && api.contains(":projects.codec"),
        "{lib}"
    );
    // The source code of another module is not the library that it says it is published as.
    let mut source = rules.clone();
    source["@m//:http"] =
        json!({"kind":"java_library","srcs":["@m//:H.java"],"tags":["maven_coordinates=h:http:2"]});
    assert!(make(&source, "").err().unwrap().contains("needs --maven"));
    let own = make(&rules, "--repository https://own.example/m2").unwrap();
    assert!(own.xdl["tandoor.xdl"].contains("repositories [\"https://own.example/m2\", :google"));
    let mut two = rules.clone();
    two["//:codec"]["deps"] = json!(["@m//:other"]);
    let clash = make(&two, "--maven @m//:other=h:http:1").err().unwrap();
    assert!(
        clash.contains("h:http:1") && clash.contains("h:http:2"),
        "{clash}"
    );
}

#[test]
fn buck_libraries_come_from_their_download_and_bring_nothing_else() {
    let tmp = workspace(&["p/A.kt", "p/res/a.txt"]);
    let opt = parse("--buck2 //p:lib --dry-run --query-arg=--target-platforms=x//:y").unwrap();
    assert_eq!(opt.query, ["--target-platforms=x//:y"]);
    let g = query::buck(
        json!({
            "c//p:lib (x)": {"buck.type":"kotlin_library","srcs":["c//p/A.kt"],"deps":["c//t:j (x)"],"java_version":"11",
                "resources":["c//p/res/a.txt"],"resources_root":"res","extra_kotlinc_arguments":["-Xopt-in=a.B"]},
            "c//t:j (x)": {"buck.type":"prebuilt_jar","binary_jar":"c//t:j-remote (x)","deps":["c//t:k (x)"]},
            "c//t:j-remote (x)": {"buck.type":"remote_file","url":"mvn:g:j:jar:1"},
            "c//t:k (x)": {"buck.type":"prebuilt_jar","binary_jar":"c//t:k-remote (x)"},
            "c//t:k-remote (x)": {"buck.type":"remote_file","url":"mvn:g:k:jar:2"},
        }),
        "c",
    )
    .unwrap();
    let p = convert::plan(&tmp.0, &g, &opt, None).unwrap();
    let lib = &p.xdl["p/lib/tandoor.xdl"];
    for want in [
        "java 11",
        "moduleName \"p.lib\"",
        "optIn [\"a.B\"]",
        "library \"g:j:1\"",
        "library \"g:k:2\"",
        "transitive false",
    ] {
        assert!(lib.contains(want), "{want} in {lib}");
    }
    assert!(p
        .sources
        .contains_key(Path::new("p/lib/src/main/resources/a.txt")));
}

#[test]
fn buck_flags_groups_and_processors_are_not_guessed() {
    let tmp = workspace(&["p/A.kt", "p/res/a.txt", "p/T.kt"]);
    let opt = parse("--buck2 //p:lib --dry-run --test-target //p:t").unwrap();
    let make = |lib: Value, test: Value| {
        let mut data = json!({
            "c//p:lib (x)": {"buck.type":"kotlin_library","srcs":["c//p/A.kt"]},
            "c//p:t (x)": {"buck.type":"kotlin_test","srcs":["c//p/T.kt"],"deps":[{"arm":"c//p:lib (x)","x86":"c//p:lib (y)"}]},
            "c//p:g (x)": {"buck.type":"filegroup","srcs":["c//p/res/a.txt"]},
        });
        for (key, more) in [("c//p:lib (x)", lib), ("c//p:t (x)", test)] {
            data[key]
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
        }
        convert::plan(&tmp.0, &query::buck(data, "c").unwrap(), &opt, None)
    };
    // The flags of the library would also count for its test.
    let flag = json!({"extra_kotlinc_arguments":["-Xa=b//c (d)"]});
    assert!(make(flag.clone(), json!({})).is_err());
    let opt_in = json!({"extra_kotlinc_arguments":["-opt-in=a.B"]});
    assert!(make(opt_in, json!({"_build_only_native_code":true})).is_ok());
    let p = make(flag.clone(), flag.clone()).unwrap();
    assert!(p.xdl["p/lib/tandoor.xdl"].contains("-Xa=b//c (d)"));
    assert!(make(json!({}), flag).is_err());
    assert!(make(
        json!({"extra_kotlinc_arguments":["-Xf=$(location :x)"]}),
        json!({})
    )
    .is_err());
    assert!(make(
        json!({"resources":["c//p:g (x)"],"resources_root":"res"}),
        json!({})
    )
    .is_err());
}
