# Passing javac options to kapt

Tandoor applies these options while javac processes Java sources and Kotlin stubs for main and unit tests. Changing an option reruns kapt. Ordinary Java compilation keeps its own settings.

```kotlin
kapt {
    javacOptions {
        option("-Xmaxerrs", "128")
        option("-parameters")
    }
}
```

In `tandoor.xdl`, use an empty string for a flag.

```xdl
kotlin {
  kapt {
    javacOptions ["-Xmaxerrs": "128", "-parameters": ""]
  }
}
```

- `-Xmaxerrs` and `-Xmaxwarns` take a decimal count from 0 through 2147483647. Zero removes the limit.
- `-encoding` accepts `UTF-8`.
- Flags include `-parameters`, `-Werror`, `-nowarn`, `-deprecation`, `-implicit:none`, `-Xdiags:compact` and `-Xdiags:verbose`.
- Use `-Xlint` alone or with one of `:all`, `:none`, `:processing`, `:-processing`, `:deprecation` or `:unchecked`.

Use `arguments [name: "value"]` for processor arguments. Import checks both tasks against these settings and the Java source level. Other options, task-specific overrides and compile-classpath discovery block import. Declare processors in `kapt` and `kaptTest` so Tandoor can lock their paths.

With `dataBinding {}` and `kotlin { kapt {} }`, Tandoor adds the binding compiler to kapt and supplies Android's processor arguments. Kotlin can declare binding adapters and bindable properties and use the generated `BR` class.
