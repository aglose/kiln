# For AI agents

Kiln makes Gradle builds start faster, without changing them. The recipes are skills in `.claude/skills/`; any agent can read them as plain text.

| Asked to | Read |
|---|---|
| try it on a project, say whether it is worth it | `.claude/skills/kiln-spike/SKILL.md` |
| fix "the saved setup was not reused" or turn on the configuration cache | `.claude/skills/kiln-config-cache/SKILL.md` |
| add it to CI | `.claude/skills/kiln-ci/SKILL.md` |
| use it next to greenlight, axiom, apksim, or any step that reads what Gradle made | `.claude/skills/kiln-tools/SKILL.md` |
| understand or tune what is skipped | `.claude/skills/kiln-affected/SKILL.md` |
| build without Gradle at all, or move build files to Kiln | `.claude/skills/kiln-import/SKILL.md`, and `engine/DESIGN.md` for how it works |
| take it out again | `.claude/skills/kiln-rollback/SKILL.md` |

Rules: measure before and after with the same command; change one thing at a time; never claim a gain you did not measure; never push to a main branch; never put `GRADLE_ENCRYPTION_KEY` in a file or a log.

Working on the engine: `cargo test --workspace` in `engine/`. What it builds must stay equal, byte for byte, to its own clean build after any edit.

Working on Kiln itself: `python3 tests/run.py GRADLE_FOLDER...` must pass on at least Gradle 8.6, 8.14, 9.0 and the newest. `gradle/kiln.init.gradle` is part of Gradle's cache key, so an edit there makes every saved setup useless once. When in doubt, Kiln must run more, never less.
