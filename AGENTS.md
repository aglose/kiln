# For AI agents

Tandoor has two executables. The Rust engine (`engine/target/release/tandoor`) builds Kotlin and Android projects from XDL without Gradle. The Python companion (`./tandoor`, `./tandoorw`) reuses Gradle setup in CI. See the [quickstart](README.md#quickstart) and [measured comparison](README.md#benchmarks). Any agent can read the recipes in `.claude/skills/` as plain text.

| Asked to | Read |
|---|---|
| evaluate the Gradle companion | `.claude/skills/tandoor-spike/SKILL.md` |
| migrate from Bazel or Buck (Buck2) | [Configured target import](docs/migration.md). Start with `import --bazel //pkg:name --dry-run --json` or `--buck2`. Use a new output directory and verify the result against the original build. |
| see why the engine rebuilt something | [Build explanations](engine/WHY.md) |
| fix "the saved setup was not reused" or turn on the configuration cache | `.claude/skills/tandoor-config-cache/SKILL.md` |
| add it to CI | [Engine CI](engine/CI.md) or `.claude/skills/tandoor-ci/SKILL.md` for the companion |
| use it next to greenlight, axiom, apksim, or any step that reads what Gradle made | `.claude/skills/tandoor-tools/SKILL.md` |
| understand or tune what is skipped | `.claude/skills/tandoor-affected/SKILL.md` |
| migrate a Gradle project to the engine | `.claude/skills/tandoor-import/SKILL.md`, and `engine/DESIGN.md` for how it works |
| take it out again | `.claude/skills/tandoor-rollback/SKILL.md` |

Rules: measure before and after with the same command; change one thing at a time; never claim a gain you did not measure; never push to a main branch; never put `GRADLE_ENCRYPTION_KEY` in a file or a log.

Working on the engine: `cargo test --workspace` in `engine/`. Pull requests run only a short check, so before merging run the full suite's part that covers the change: `gh workflow run engine-full.yml --ref BRANCH -f suite=NAME` (`engine/CI.md` lists them). Put related changes in one pull request, and push when it is ready, because every push costs a run. What it builds must stay equal, byte for byte, to its own clean build after any edit.

Working on Tandoor itself: `python3 tests/run.py GRADLE_FOLDER...` must pass on at least Gradle 8.6, 8.14, 9.0 and the newest. `gradle/tandoor.init.gradle` is part of Gradle's cache key, so an edit there makes every saved setup useless once. When in doubt, Tandoor must run more, never less.
