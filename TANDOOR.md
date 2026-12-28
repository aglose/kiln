# Tandoor migration and product plan

The desktop app is planned separately from the rename. Keep the Gradle accelerator and the independent Rust engine available from day one.

## What the app should do

Start with a macOS desktop client for Android developers and keep the CLI usable on Linux CI. Proposed implementation is SwiftUI over a versioned, local JSON interface to the engine. Validate this with a small prototype before committing to a UI framework. The CLI remains the source of build decisions. No second build graph or cloud account is required.

| Milestone | User outcome | Acceptance test |
| --- | --- | --- |
| A. First build | Open a repo, review trust, see toolchain problems, select Gradle or native mode, choose module and variant, build, cancel and locate the APK | A new user builds a sample from a path containing spaces. Opening a project alone runs no project code. Cancellation leaves no worker or partial artifact presented as successful. |
| B. Daily development | Browse modules and dependencies, inspect a task timeline and cache misses, navigate diagnostics, rerun tests, inspect lint findings, install and launch on a chosen device | Build and edit HomeSafe, run host and apksim suites, reproduce a failure and show the equivalent CLI command. Reconcile JUnit totals and show skipped tests. |
| C. Migration and performance | Preview Gradle import changes, explain gaps, compare artifacts and benchmark clean, warm, Kotlin implementation and ABI edits with memory and timing | Run paired alternating trials on pinned HomeSafe, DuckDuckGo and Now in Android. Show raw samples, failures, machine details and parity status. Never silently accept gaps. |
| D. CI and distribution | See PR checks and runner availability, inspect sanitized logs, download artifacts, manage toolchains and cache limits, install signed updates | Demonstrate hosted fallback, offline history, accessibility, redaction, update verification and rollback. Keep release signing in protected CI. |

First vertical slice: a read-only project picker, an explicit trust decision, toolchain diagnostics, one streamed debug build and its artifact. Specify event version, run ID, step ID, progress, diagnostic location, exit status and cancellation. Launch subprocesses with argument arrays. Exclude secrets and environment dumps from history. Test unsupported CLI versions, crashes and disconnects. Defer iOS and Windows UI work until Android workflows are reliable.
