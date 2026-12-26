# Passing javac limits to kapt

Kiln imports the diagnostic limits that Gradle passes to javac during annotation processing. This Gradle Kotlin build script limits javac to 128 errors and 64 warnings.

```kotlin
kapt {
    javacOptions {
        option("-Xmaxerrs", "128")
        option("-Xmaxwarns", "64")
    }
}
```

Kiln writes the same limits in the module's `kiln.xdl`.

```xdl
kotlin {
  kapt {
    javacOptions ["-Xmaxerrs": "128", "-Xmaxwarns": "64"]
  }
}
```

Use a decimal count from 0 through 2147483647. Zero removes that limit. These options apply to javac when it processes Kotlin stubs and Java sources for main and unit tests. They leave ordinary Java compilation alone. Changing either limit reruns kapt. For processor arguments such as `-Aname=value`, use `arguments [name: "value"]` inside `kapt`.

Import checks both tasks against the module setting and the Java source level. Different task overrides, other javac options and explicit compile-classpath discovery still block import. Declare processors in `kapt` and `kaptTest` so Kiln can lock their paths.
