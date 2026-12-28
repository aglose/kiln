# Declared build steps

A module can run a pinned WebAssembly tool during its build. Tandoor interprets it in process and gives it only the declared bytes. Reading the XDL or running `tandoor check` never executes a tool. Use this for small deterministic generators and validation, such as deriving a config asset from a directory of checked-in patches.

## Declare the tool

Build the tool for `wasm32` with no WASI imports. Check in the binary with the module, compute its SHA-256 with `shasum -a 256 tools/config.wasm`, and replace the placeholder below. Review changes to the pin just like changes to a dependency lock.

```xdl
steps [
  config: {
    tool "tools/config.wasm"
    sha256 "<64 lowercase hex digits>"
    attach "generatedAssets"
    inputs ["config/patches", "config/defaults.json"]
    args ["debug"]
    outputs ["config/merged.json"]
    cache true
  }
]
```

Tool and input paths start in the module directory. Declare regular files or directories with disjoint contents. Tandoor expands directories recursively, including hidden files, and orders files by their UTF-8 relative paths. Avoid links, parent references, build directories and VCS metadata. Empty directories contribute no files. The tool receives arguments as literal UTF-8 strings. A generator cannot consume another generator's output.

| Attachment | Output contract |
|---|---|
| `generatedSources` | Java or Kotlin files for the production module, visible to KSP and kapt |
| `generatedResources` | Android files relative to `res/`, for example `values/config.xml` |
| `generatedAssets` | Android files relative to `assets/` |
| `classes` | JVM class files under package-relative paths, visible during compilation and packaging |
| `apkCheck` | No outputs. An application APK build appends the final APKs to the inputs in split order under `@apk/`. A failure fails the build. Bundle builds skip APK checks. |

Each generator owns one output directory under the module's `.tandoor` variant tree. Declare every output exactly once. Tandoor verifies the tool digest, input paths and bytes, arguments, output names and output bytes before reusing a result. A missing, edited or extra file invalidates reuse. A tool change needs a new pin. An existing Gradle comparison goes stale if the step declaration changes. Import reports a gap for a custom step because it cannot establish equivalence with an arbitrary Gradle task.

## Write a tool

Export linear memory as `memory` and a function `run() -> i32`. Return zero for success. A trap or nonzero result discards the attempted outputs. The only available imports use the module name `tandoor` and 32-bit integers.

| Function | Behavior |
|---|---|
| `count(kind) -> i32` | Number of entries for this kind |
| `read(kind, index, offset, pointer, capacity) -> i32` | Copy up to capacity bytes into guest memory. Return the bytes available from offset before copying. Use capacity zero to query size. |
| `emit(index, pointer, size)` | Supply the complete bytes for one declared output. The index must exist and may be used once. |

Kinds are 0 for input names, 1 for input bytes, 2 for arguments and 3 for output names. Indices and offsets start at zero. Strings have no terminator. Read large files in chunks. Each invocation has 100 million interpreter fuel units, 64 MiB of linear memory, a 16 MiB tool limit, 512 MiB of input files, a 1 GiB cumulative read budget and 64 MiB of outputs. There is no ambient filesystem, process, network, environment or clock interface. Tools can still emit code that runs in downstream compilers and applications. Review tools and their inputs before use.

[The integration fixture](tests/steps.py) compiles a small C tool with Clang and Rust's bundled WebAssembly linker. Run `python3 engine/tests/steps.py` with Tandoor, Clang with wasm32 support, Rust and a JDK on PATH. Set `CLANG` to select another compiler.

## Share generator results

By default a step only reuses its own build outputs. With `cache true`, generators can also restore verified results from the trusted local Tandoor store, including in another checkout. They are part of the [action cache](CACHE.md), which covers eviction and an optional server. The cache key includes the tool pin, declaration, input names and input digests. Tandoor verifies cached results before use and runs the tool if verification fails. `tandoor cache gc --max-bytes 0` discards the cache. Leave caching off for sensitive outputs or when the store or server has untrusted writers. APK checks always stay local to the build tree.
