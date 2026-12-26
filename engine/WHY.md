# Explain a build

Ask about a module immediately after a build. This works for both applications and libraries.

```sh
kiln build :app --variant playDebug
kiln why :app
kiln why :common-utils --variant playDebug --json
```

`kiln why` reads the recorded decisions without starting Java, resolving libraries or evaluating build files. It describes the last `kiln build` or `kiln run` in this output directory. Edits since then do not change the explanation. Use `--variant` to check that the report is for the expected variant. A standalone JVM build uses `main`.

Each step that did work has the same reason as in `kiln build --steps`. For a Kotlin dependency change, Kiln can also show the before and after ABI snapshot IDs and a hash of one name that the module looked up. These IDs come from the compiler's comparison of the dependency classpath. The snapshot IDs refer to one changed input. The matched name can come from anywhere in that classpath. If the lookup history is incomplete, Kiln reports that it recompiled conservatively.

A module can skip Kotlin compilation even when a dependency changed. Look for an unchanged ABI, no changed names, or changed names that the module never looked up. For Java, Kiln reports changes to class signatures and whether the compiler could skip work. Skipped steps appear only when a comparison supplied evidence. An unchanged build can have an empty step list.

With `--json`, the result includes `module`, `targets`, `variant`, `finished` (Unix seconds), `status` and `steps`. Each step includes `step`, `ran` and `why`.

| Status | Meaning |
|---|---|
| `ran` | At least one step for this module reported work. |
| `skipped` | The module was in the build plan and no step for it reported work. |
| `not_planned` | The build knew this module but did not need it for the requested targets. |

An unknown module, a different variant, or a missing or unreadable report fails the command. Kiln clears the old report when it starts the next build and writes a new one atomically after success. An interrupted or failed build leaves no report. A build whose input files changed while it ran also leaves no report. The report lives in `.kiln/why.json`, or in the directory selected by `KILN_OUT`. Keep that directory specific to one project.
