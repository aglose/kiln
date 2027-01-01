# Kotlin 2.5.0 structural edits

## Method

Use the [local race](../../LOCAL-RACE.md) with `structural=true`.
Each hosted runner alternates five warmed editing sessions. Each session
adds statements and locals or whole functions to existing files at three
levels, first adjacent to plain declarations and then beside annotated
declarations with explicit modifiers. The two Compose edits add a call
and a modifier. The second edit runs after the compiler has already
processed this file. The cases have a fixed order, so differences between
them cannot be attributed to annotations alone. Every timed APK matches
the baseline's signed APK. A separate clean build checks the cumulative
edits at the end of each session.

Each cell gives median wall seconds and the range. Details give every
pair, including losses. `gradle` uses the heap selected on that runner.
`gradle-project` gives the project's own settings when the tuned heap won.
`gradle-ic` adds only `kotlin.jvm.enableIncrementalCompilationOfCommonSources=true`
to the project settings. Rank by candidate time minus half the lowest
Gradle median in the row. Peak memory is the sampled sum of build-process
RSS. Available memory is host-wide even in the two-CPU, 8 GiB scope.

## With the Metro guard

The two runs below use the same baseline and candidate. They include
the module-wide Metro guard from #122. Both predate #134 and the
action-cache correction in #138. The first run adds statements,
functions and Compose calls. The second repeats the original edits
from #130, including string literals. Both passed the signed APK checks.

Adding a Compose call fell from 13.46 to 4.28 seconds. The annotated
case fell from 7.98 to 2.54 seconds. Both are faster than the Gradle
common-source opt-in, but still 1.98 and 0.87 seconds above half of
its time. In the largest remaining gap, middle-module statements took
19.33 seconds including 18.59 in Kotlin. This module still needs the
whole compiler for Metro lookups. Adding an annotated function in the
middle module rose from 7.79 to 8.45 seconds.

The first Compose literal took 3.58 seconds instead of 11.23. Later
literals in the same file lost the isolated compiler benefit from #131.
Their median rose from 2.81 to 3.52 seconds. The five edits together
took 17.67 seconds against 22.43. A no-change server restart rose
from 70 to 82 ms. Keep the two compiler paths separate. A string-only
replacement has no matching incremental graph for a subsequent statement.
The restart test still verifies isolated edits in a Metro module.

### KotlinConf · 4 CPUs · [run 53000847441](https://github.com/aglose/tandoor/actions/runs/53000847441)

Baseline `5ecaef1`, candidate `9850536`. Gradle used `project` after these three fresh edits for each heap setting.

project 3.93, 3.20, 2.94 s | 6g 3.31, 3.01, 3.32 s

gradle peaked at 3712 MiB and left at least 11276 MiB available.
gradle-ic peaked at 3552 MiB and left at least 11414 MiB available.
main peaked at 2506 MiB and left at least 12492 MiB available.
candidate peaked at 2713 MiB and left at least 12283 MiB available.

| Case | gradle | gradle-ic | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|---:|
| middle-statements | 25.13 (24.80–25.62) | 11.05 (10.86–11.34) | 19.42 (19.28–19.48) | 19.33 (18.91–19.81) | +13.80 |
| middle-statements-annotated | 15.97 (15.79–16.10) | 8.08 (7.94–8.36) | 11.19 (10.97–12.06) | 10.96 (10.59–11.27) | +6.91 |
| low-function-annotated | 2.67 (2.60–2.76) | 2.23 (2.12–2.37) | 8.24 (7.31–8.66) | 7.35 (7.13–8.22) | +6.23 |
| low-function | 2.66 (2.55–2.71) | 2.30 (2.07–2.36) | 8.02 (7.83–8.68) | 6.88 (6.67–7.93) | +5.73 |
| middle-function-annotated | 12.18 (11.56–13.20) | 6.69 (6.29–6.92) | 7.79 (7.41–8.86) | 8.45 (7.72–9.03) | +5.11 |
| middle-function | 13.77 (12.99–14.50) | 7.52 (7.25–7.63) | 8.87 (8.82–10.18) | 8.85 (8.45–10.22) | +5.10 |
| low-statements | 2.40 (2.33–2.51) | 1.75 (1.67–1.79) | 6.14 (5.97–6.41) | 3.62 (3.59–3.71) | +2.75 |
| compose-call | 7.81 (7.53–8.47) | 4.62 (4.21–4.63) | 13.46 (13.39–13.87) | 4.28 (4.22–4.36) | +1.98 |
| compose-call-annotated | 6.88 (6.44–7.17) | 3.34 (3.21–3.73) | 7.98 (7.65–8.42) | 2.54 (2.44–2.93) | +0.87 |
| app-statements | 3.92 (3.87–4.15) | 4.05 (3.82–4.16) | 2.25 (2.21–3.05) | 2.24 (2.19–2.99) | +0.28 |
| app-statements-annotated | 3.26 (3.20–3.37) | 3.32 (3.12–3.39) | 1.83 (1.75–1.94) | 1.83 (1.70–1.92) | +0.20 |
| app-function | 3.14 (2.84–3.40) | 3.26 (2.93–3.36) | 1.59 (1.54–1.63) | 1.63 (1.58–1.76) | +0.06 |
| app-function-annotated | 2.90 (2.80–2.93) | 2.96 (2.92–3.02) | 1.50 (1.35–1.61) | 1.41 (1.37–1.54) | -0.04 |
| low-statements-annotated | 2.39 (2.35–2.50) | 1.83 (1.69–1.92) | 2.26 (1.89–2.35) | 0.694 (0.667–0.750) | -0.22 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. gradle → gradle-ic → main → candidate
2. candidate → main → gradle-ic → gradle
3. gradle → gradle-ic → main → candidate
4. candidate → main → gradle-ic → gradle
5. gradle → gradle-ic → main → candidate

| Case | gradle | gradle-ic | main | candidate |
|---|---|---|---|---|
| middle-statements | 25.625 / 25.126 / 24.801 / 25.113 / 25.174 | 11.052 / 10.984 / 10.865 / 11.336 / 11.214 | 19.479 / 19.419 / 19.343 / 19.284 / 19.465 | 19.814 / 19.327 / 19.406 / 18.908 / 19.073 |
| middle-statements-annotated | 16.072 / 15.949 / 15.795 / 15.973 / 16.100 | 7.972 / 7.941 / 8.361 / 8.187 / 8.084 | 11.115 / 11.485 / 10.975 / 12.063 / 11.192 | 11.269 / 10.642 / 10.592 / 11.139 / 10.956 |
| low-function-annotated | 2.597 / 2.643 / 2.735 / 2.670 / 2.761 | 2.207 / 2.117 / 2.233 / 2.305 / 2.369 | 7.602 / 7.311 / 8.242 / 8.648 / 8.663 | 7.348 / 7.129 / 7.160 / 8.167 / 8.224 |
| low-function | 2.662 / 2.554 / 2.582 / 2.682 / 2.712 | 2.313 / 2.071 / 2.304 / 2.359 / 2.281 | 8.070 / 8.015 / 8.676 / 7.834 / 7.953 | 6.705 / 7.933 / 7.481 / 6.670 / 6.881 |
| middle-function-annotated | 11.964 / 12.182 / 11.562 / 13.199 / 12.184 | 6.342 / 6.688 / 6.287 / 6.820 / 6.919 | 7.414 / 7.948 / 8.858 / 7.786 / 7.771 | 7.720 / 9.035 / 8.426 / 8.880 / 8.452 |
| middle-function | 13.483 / 14.495 / 14.303 / 13.771 / 12.988 | 7.516 / 7.249 / 7.630 / 7.581 / 7.400 | 10.183 / 8.869 / 8.820 / 8.856 / 9.410 | 10.217 / 8.452 / 8.724 / 9.219 / 8.854 |
| low-statements | 2.333 / 2.511 / 2.397 / 2.468 / 2.348 | 1.791 / 1.682 / 1.671 / 1.750 / 1.770 | 6.287 / 6.411 / 5.973 / 6.141 / 6.135 | 3.623 / 3.591 / 3.595 / 3.631 / 3.706 |
| compose-call | 7.530 / 7.810 / 7.580 / 8.402 / 8.473 | 4.629 / 4.629 / 4.213 / 4.616 / 4.559 | 13.870 / 13.574 / 13.456 / 13.388 / 13.459 | 4.250 / 4.360 / 4.316 / 4.219 / 4.285 |
| compose-call-annotated | 6.876 / 6.820 / 6.439 / 7.042 / 7.168 | 3.211 / 3.343 / 3.734 / 3.359 / 3.285 | 7.819 / 7.979 / 8.072 / 7.651 / 8.418 | 2.925 / 2.435 / 2.543 / 2.437 / 2.574 |
| app-statements | 4.152 / 3.867 / 3.910 / 3.919 / 4.131 | 4.141 / 4.054 / 3.816 / 3.980 / 4.160 | 3.046 / 2.211 / 2.240 / 2.251 / 2.317 | 2.990 / 2.238 / 2.243 / 2.189 / 2.287 |
| app-statements-annotated | 3.200 / 3.214 / 3.262 / 3.360 / 3.369 | 3.319 / 3.170 / 3.329 / 3.387 / 3.118 | 1.848 / 1.752 / 1.826 / 1.826 / 1.936 | 1.798 / 1.697 / 1.831 / 1.854 / 1.920 |
| app-function | 2.842 / 3.071 / 3.401 / 3.255 / 3.136 | 2.930 / 3.287 / 3.143 / 3.255 / 3.361 | 1.535 / 1.605 / 1.589 / 1.632 / 1.595 | 1.576 / 1.621 / 1.625 / 1.765 / 1.728 |
| app-function-annotated | 2.903 / 2.802 / 2.811 / 2.931 / 2.910 | 2.922 / 2.921 / 3.017 / 2.972 / 2.958 | 1.537 / 1.470 / 1.346 / 1.498 / 1.611 | 1.378 / 1.457 / 1.544 / 1.366 / 1.414 |
| low-statements-annotated | 2.498 / 2.382 / 2.386 / 2.441 / 2.353 | 1.734 / 1.887 / 1.834 / 1.691 / 1.915 | 1.894 / 1.899 / 2.255 / 2.348 / 2.336 | 0.668 / 0.667 / 0.694 / 0.749 / 0.750 |

</details>

### KotlinConf · 4 CPUs · [run 53000850901](https://github.com/aglose/tandoor/actions/runs/53000850901)

Baseline `5ecaef1`, candidate `9850536`. Gradle used `project` after these three fresh edits for each heap setting.

project 3.21, 2.65, 2.63 s | 6g 2.84, 2.32, 2.75 s

gradle peaked at 4601 MiB and left at least 10417 MiB available.
main peaked at 2498 MiB and left at least 12517 MiB available.
candidate peaked at 2483 MiB and left at least 12527 MiB available.

| Case | gradle | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|
| middle-string | 19.92 (19.70–20.47) | 15.47 (14.96–15.88) | 15.30 (14.77–15.71) | +5.34 |
| middle-signature | 12.94 (12.56–13.40) | 9.76 (8.33–10.23) | 9.33 (8.92–9.46) | +2.86 |
| low-signature | 10.95 (10.87–11.15) | 8.36 (7.53–8.83) | 7.76 (6.87–8.54) | +2.28 |
| low-string | 2.20 (2.18–2.44) | 4.91 (4.85–5.05) | 3.00 (2.86–3.17) | +1.89 |
| compose-string | 6.56 (6.08–6.74) | 2.81 (2.78–11.23) | 3.53 (3.43–3.61) | +0.25 |
| manifest | 1.43 (1.37–1.49) | 0.639 (0.562–0.665) | 0.633 (0.625–0.678) | -0.08 |
| app-string | 3.08 (3.02–3.16) | 1.27 (1.24–1.34) | 1.23 (1.18–1.25) | -0.32 |
| branch | 1.12 (1.08–1.20) | 0.200 (0.198–0.246) | 0.196 (0.191–0.204) | -0.36 |
| undo | 1.17 (1.15–1.19) | 0.209 (0.207–0.223) | 0.209 (0.203–0.215) | -0.38 |
| new-resource | 2.18 (2.12–2.26) | 0.745 (0.724–0.823) | 0.713 (0.705–0.769) | -0.38 |
| test | 2.39 (2.34–2.56) | 0.707 (0.676–0.718) | 0.732 (0.707–0.830) | -0.46 |
| unchanged | 1.01 (0.963–1.06) | 0.035 (0.034–0.036) | 0.036 (0.034–0.037) | -0.47 |
| app-signature | 3.44 (3.19–3.77) | 1.21 (1.06–1.48) | 1.24 (1.04–1.41) | -0.48 |
| value | 1.82 (1.80–1.87) | 0.395 (0.393–0.478) | 0.420 (0.403–0.442) | -0.49 |
| restart | 7.84 (7.78–7.96) | 0.070 (0.066–0.074) | 0.082 (0.081–0.093) | -3.84 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. gradle → main → candidate
2. candidate → main → gradle
3. gradle → main → candidate
4. candidate → main → gradle
5. gradle → main → candidate

| Case | gradle | main | candidate |
|---|---|---|---|
| middle-string | 19.917 / 20.034 / 19.781 / 19.695 / 20.468 | 15.707 / 15.879 / 15.001 / 15.467 / 14.962 | 15.708 / 15.302 / 14.771 / 15.051 / 15.665 |
| middle-signature | 13.074 / 12.565 / 12.723 / 13.395 / 12.938 | 9.691 / 10.173 / 9.762 / 8.332 / 10.232 | 9.327 / 8.915 / 9.456 / 9.445 / 9.050 |
| low-signature | 10.950 / 11.150 / 11.111 / 10.870 / 10.886 | 8.827 / 8.364 / 7.573 / 8.786 / 7.529 | 7.860 / 7.758 / 6.869 / 7.652 / 8.541 |
| low-string | 2.392 / 2.438 / 2.200 / 2.181 / 2.203 | 4.851 / 4.950 / 4.893 / 4.905 / 5.045 | 2.995 / 2.861 / 3.035 / 2.959 / 3.173 |
| compose-string | 6.557 / 6.695 / 6.456 / 6.736 / 6.081 | 11.228 / 2.814 / 2.775 / 2.815 / 2.799 | 3.584 / 3.515 / 3.533 / 3.606 / 3.434 |
| manifest | 1.488 / 1.431 / 1.427 / 1.439 / 1.374 | 0.665 / 0.629 / 0.643 / 0.562 / 0.639 | 0.678 / 0.633 / 0.664 / 0.625 / 0.633 |
| app-string | 3.020 / 3.137 / 3.162 / 3.031 / 3.082 | 1.257 / 1.271 / 1.236 / 1.336 / 1.318 | 1.202 / 1.226 / 1.244 / 1.177 / 1.246 |
| branch | 1.125 / 1.077 / 1.088 / 1.115 / 1.195 | 0.200 / 0.198 / 0.246 / 0.200 / 0.198 | 0.194 / 0.204 / 0.191 / 0.196 / 0.204 |
| undo | 1.171 / 1.149 / 1.177 / 1.188 / 1.150 | 0.223 / 0.215 / 0.209 / 0.209 / 0.207 | 0.209 / 0.215 / 0.211 / 0.203 / 0.203 |
| new-resource | 2.183 / 2.257 / 2.120 / 2.199 / 2.135 | 0.823 / 0.724 / 0.765 / 0.745 / 0.739 | 0.710 / 0.753 / 0.705 / 0.713 / 0.769 |
| test | 2.388 / 2.373 / 2.338 / 2.415 / 2.557 | 0.707 / 0.699 / 0.713 / 0.676 / 0.718 | 0.722 / 0.830 / 0.707 / 0.753 / 0.732 |
| unchanged | 1.016 / 1.060 / 0.963 / 1.007 / 0.978 | 0.036 / 0.034 / 0.036 / 0.035 / 0.035 | 0.037 / 0.036 / 0.034 / 0.036 / 0.037 |
| app-signature | 3.194 / 3.663 / 3.440 / 3.389 / 3.770 | 1.477 / 1.063 / 1.098 / 1.208 / 1.208 | 1.412 / 1.414 / 1.224 / 1.240 / 1.036 |
| value | 1.804 / 1.824 / 1.843 / 1.866 / 1.812 | 0.478 / 0.395 / 0.407 / 0.395 / 0.393 | 0.442 / 0.403 / 0.425 / 0.406 / 0.420 |
| restart | 7.965 / 7.912 / 7.843 / 7.816 / 7.782 | 0.070 / 0.066 / 0.071 / 0.068 / 0.074 | 0.082 / 0.090 / 0.093 / 0.082 / 0.081 |

</details>

## Historical experiments before the Metro guard

The next two runs predate the integration of #122. They used a broader
prototype that included libraries applying Metro. The merged guard
excludes such libraries from fragment IC because of module-wide lookup
effects. These runs document the investigation. Their middle-module
and downstream results do not establish a gain for the integrated code.

All ten KMP medians improved on both prototype hosts. Adding a low-level function
passed the half-time target on both. The first middle edit and first
Compose call still miss it. On four CPUs, Kotlin took 6.04 of the first
middle edit's 6.83 seconds and 2.74 of the Compose call's 4.03 seconds.
Dexing took another 0.98 seconds on that Compose edit. Gradle's opt-in
beats Tandoor on the first Compose call on both hosts. The four app
edits exercise the existing Android compiler path.

These runs used `847cac1` against `0712f0c`. Subsequent work corrected
classification of soft keywords and callable references and extended
diagnostic checks. The KotlinConf inputs passed both versions of the
delegation guard. The public fixture and compiler configuration are
unchanged.

### KotlinConf · 4 CPUs · [run 52977944584](https://github.com/aglose/tandoor/actions/runs/52977944584)

Baseline `0712f0c`, candidate `847cac1`. Gradle used `project` after these three fresh edits for each heap setting.

project 3.17, 2.65, 2.68 s | 6g 2.96, 2.40, 2.91 s

gradle peaked at 3690 MiB and left at least 11314 MiB available.
gradle-ic peaked at 3468 MiB and left at least 11545 MiB available.
main peaked at 2778 MiB and left at least 12232 MiB available.
candidate peaked at 2279 MiB and left at least 12722 MiB available.

| Case | gradle | gradle-ic | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|---:|
| low-statements | 2.08 (1.82–2.15) | 1.47 (1.35–1.57) | 5.34 (5.07–5.45) | 3.19 (3.13–3.29) | +2.46 |
| compose-call | 6.48 (6.05–6.80) | 3.83 (3.51–3.98) | 11.05 (10.60–11.49) | 4.03 (3.87–4.10) | +2.11 |
| middle-statements | 20.87 (19.81–20.91) | 9.70 (8.99–9.93) | 16.66 (15.91–17.49) | 6.83 (6.70–7.10) | +1.98 |
| middle-statements-annotated | 13.17 (12.38–13.28) | 6.49 (6.25–6.71) | 8.69 (8.63–9.41) | 4.09 (4.08–4.23) | +0.85 |
| compose-call-annotated | 5.52 (5.31–5.76) | 2.83 (2.67–2.86) | 6.76 (6.52–6.85) | 2.14 (2.07–2.94) | +0.73 |
| middle-function-annotated | 10.13 (9.71–11.01) | 5.36 (4.76–5.44) | 6.71 (6.37–7.36) | 3.37 (3.36–3.59) | +0.69 |
| middle-function | 10.88 (10.57–11.80) | 6.03 (5.78–6.26) | 7.33 (6.95–8.58) | 3.33 (3.26–3.45) | +0.32 |
| low-statements-annotated | 2.05 (1.78–2.13) | 1.50 (1.39–1.57) | 2.03 (1.89–2.15) | 0.767 (0.729–0.802) | +0.02 |
| app-statements-annotated | 2.78 (2.52–2.81) | 2.69 (2.61–2.75) | 1.21 (1.19–1.31) | 1.25 (1.17–1.34) | -0.10 |
| low-function | 2.10 (2.06–2.38) | 1.90 (1.73–2.00) | 7.49 (6.81–7.82) | 0.849 (0.793–0.927) | -0.10 |
| app-function-annotated | 2.46 (2.23–2.57) | 2.44 (2.40–2.53) | 1.10 (1.04–1.16) | 1.09 (1.03–1.16) | -0.13 |
| app-statements | 3.42 (3.06–3.47) | 3.39 (3.24–3.45) | 1.50 (1.43–1.64) | 1.56 (1.50–1.60) | -0.13 |
| app-function | 2.69 (2.35–2.87) | 2.72 (2.61–2.85) | 1.19 (1.09–1.21) | 1.14 (1.10–1.29) | -0.21 |
| low-function-annotated | 2.19 (2.05–2.48) | 1.85 (1.80–2.01) | 7.25 (6.66–7.65) | 0.716 (0.695–0.766) | -0.21 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. gradle → gradle-ic → main → candidate
2. candidate → main → gradle-ic → gradle
3. gradle → gradle-ic → main → candidate
4. candidate → main → gradle-ic → gradle
5. gradle → gradle-ic → main → candidate

| Case | gradle | gradle-ic | main | candidate |
|---|---|---|---|---|
| low-statements | 1.823 / 1.978 / 2.112 / 2.078 / 2.152 | 1.368 / 1.470 / 1.571 / 1.485 / 1.351 | 5.454 / 5.399 / 5.068 / 5.337 / 5.104 | 3.289 / 3.231 / 3.127 / 3.193 / 3.139 |
| compose-call | 6.046 / 6.796 / 6.604 / 6.196 / 6.484 | 3.834 / 3.860 / 3.511 / 3.979 / 3.619 | 11.495 / 11.178 / 11.037 / 11.049 / 10.595 | 4.020 / 3.873 / 4.025 / 4.098 / 4.098 |
| middle-statements | 19.812 / 20.524 / 20.907 / 20.870 / 20.913 | 9.930 / 9.808 / 9.700 / 9.501 / 8.991 | 16.990 / 17.488 / 16.003 / 16.659 / 15.914 | 7.096 / 6.839 / 6.705 / 6.831 / 6.746 |
| middle-statements-annotated | 12.381 / 13.277 / 13.167 / 13.121 / 13.211 | 6.249 / 6.624 / 6.490 / 6.706 / 6.394 | 8.664 / 8.692 / 8.631 / 9.412 / 9.186 | 4.184 / 4.234 / 4.077 / 4.083 / 4.095 |
| compose-call-annotated | 5.312 / 5.478 / 5.745 / 5.760 / 5.519 | 2.836 / 2.830 / 2.856 / 2.779 / 2.666 | 6.700 / 6.761 / 6.829 / 6.515 / 6.852 | 2.071 / 2.936 / 2.220 / 2.116 / 2.142 |
| middle-function-annotated | 9.713 / 9.977 / 10.238 / 11.007 / 10.125 | 4.761 / 5.411 / 5.359 / 5.330 / 5.438 | 6.366 / 6.706 / 6.620 / 7.359 / 6.990 | 3.362 / 3.368 / 3.591 / 3.587 / 3.368 |
| middle-function | 10.575 / 11.451 / 11.798 / 10.647 / 10.883 | 5.777 / 6.181 / 6.258 / 6.029 / 5.998 | 7.333 / 8.580 / 6.953 / 7.431 / 7.282 | 3.324 / 3.451 / 3.333 / 3.384 / 3.259 |
| low-statements-annotated | 1.780 / 2.043 / 2.045 / 2.133 / 2.051 | 1.477 / 1.571 / 1.501 / 1.540 / 1.386 | 2.034 / 2.023 / 2.109 / 1.892 / 2.145 | 0.802 / 0.729 / 0.746 / 0.789 / 0.767 |
| app-statements-annotated | 2.515 / 2.782 / 2.780 / 2.706 / 2.805 | 2.735 / 2.748 / 2.693 / 2.665 / 2.607 | 1.307 / 1.193 / 1.197 / 1.210 / 1.219 | 1.248 / 1.337 / 1.232 / 1.255 / 1.171 |
| low-function | 2.059 / 2.098 / 2.239 / 2.092 / 2.380 | 1.733 / 1.871 / 2.001 / 1.913 / 1.905 | 7.493 / 6.813 / 7.146 / 7.820 / 7.671 | 0.861 / 0.793 / 0.927 / 0.849 / 0.846 |
| app-function-annotated | 2.228 / 2.392 / 2.457 / 2.474 / 2.566 | 2.439 / 2.533 / 2.432 / 2.395 / 2.464 | 1.105 / 1.158 / 1.035 / 1.090 / 1.116 | 1.163 / 1.091 / 1.063 / 1.035 / 1.150 |
| app-statements | 3.274 / 3.472 / 3.452 / 3.063 / 3.422 | 3.391 / 3.300 / 3.452 / 3.387 / 3.236 | 1.637 / 1.453 / 1.497 / 1.431 / 1.579 | 1.602 / 1.502 / 1.512 / 1.573 / 1.564 |
| app-function | 2.345 / 2.618 / 2.788 / 2.870 / 2.690 | 2.817 / 2.725 / 2.849 / 2.704 / 2.612 | 1.195 / 1.181 / 1.092 / 1.191 / 1.206 | 1.193 / 1.135 / 1.293 / 1.099 / 1.139 |
| low-function-annotated | 2.054 / 2.146 / 2.359 / 2.482 / 2.189 | 1.816 / 1.804 / 1.846 / 2.015 / 1.854 | 6.658 / 7.248 / 6.961 / 7.337 / 7.648 | 0.695 / 0.766 / 0.735 / 0.716 / 0.711 |

</details>

### KotlinConf · 2 CPUs and 8 GiB · [run 52985682324](https://github.com/aglose/tandoor/actions/runs/52985682324)

Baseline `0712f0c`, candidate `847cac1`. Gradle used `6g` after these three fresh edits for each heap setting.

project 4.14, 3.17, 2.92 s | 6g 3.25, 2.86, 3.16 s

gradle-project peaked at 4203 MiB and left at least 10750 MiB available.
gradle peaked at 3976 MiB and left at least 11005 MiB available.
gradle-ic peaked at 3115 MiB and left at least 11872 MiB available.
main peaked at 2495 MiB and left at least 12507 MiB available.
candidate peaked at 2246 MiB and left at least 12738 MiB available.

| Case | gradle-project | gradle | gradle-ic | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|---:|---:|
| middle-statements | 24.14 (23.11–25.49) | 23.84 (23.47–25.57) | 11.08 (10.71–11.62) | 19.79 (18.34–20.96) | 8.36 (7.79–9.20) | +2.82 |
| low-statements | 2.33 (2.27–2.41) | 2.20 (2.10–2.68) | 1.73 (1.73–1.90) | 5.47 (5.18–5.69) | 3.12 (2.87–3.20) | +2.25 |
| compose-call | 6.76 (6.62–7.04) | 7.00 (6.69–7.27) | 4.10 (3.65–4.50) | 12.67 (12.53–13.11) | 4.19 (3.99–4.39) | +2.14 |
| compose-call-annotated | 6.57 (6.25–6.92) | 6.05 (5.81–6.13) | 3.31 (3.15–3.39) | 6.82 (6.64–7.25) | 3.02 (2.76–3.13) | +1.37 |
| middle-statements-annotated | 14.36 (14.28–15.00) | 14.34 (13.45–14.91) | 7.80 (7.67–8.29) | 10.73 (10.33–10.95) | 4.93 (4.68–5.21) | +1.03 |
| middle-function | 12.30 (11.89–13.14) | 12.05 (11.49–12.74) | 7.03 (6.76–7.72) | 8.38 (8.18–8.70) | 4.16 (3.90–4.29) | +0.65 |
| middle-function-annotated | 11.10 (10.93–11.71) | 10.94 (10.24–11.78) | 6.55 (5.99–6.66) | 7.85 (7.52–8.22) | 3.81 (3.45–4.21) | +0.54 |
| app-statements-annotated | 3.14 (2.89–3.34) | 2.87 (2.78–3.05) | 3.11 (3.00–3.28) | 1.46 (1.32–1.53) | 1.40 (1.30–1.77) | -0.04 |
| low-statements-annotated | 2.35 (2.18–2.48) | 2.08 (1.96–2.24) | 1.81 (1.73–2.10) | 2.40 (1.93–2.67) | 0.844 (0.796–0.906) | -0.06 |
| app-statements | 4.06 (3.96–4.51) | 3.59 (3.37–3.81) | 4.14 (3.93–4.21) | 1.80 (1.45–1.88) | 1.71 (1.57–1.94) | -0.08 |
| app-function-annotated | 2.86 (2.81–3.06) | 2.65 (2.49–2.68) | 2.97 (2.78–3.15) | 1.22 (1.14–1.53) | 1.21 (1.08–1.24) | -0.11 |
| app-function | 3.06 (2.85–3.34) | 2.84 (2.65–3.00) | 3.09 (2.82–3.18) | 1.34 (1.15–1.63) | 1.30 (1.18–1.42) | -0.12 |
| low-function | 2.68 (2.64–2.88) | 2.29 (2.21–2.47) | 2.46 (2.38–2.60) | 7.94 (7.80–8.14) | 0.933 (0.797–0.997) | -0.21 |
| low-function-annotated | 2.66 (2.58–2.94) | 2.31 (2.21–2.40) | 2.32 (2.18–2.37) | 6.86 (6.75–7.32) | 0.845 (0.805–0.871) | -0.31 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. candidate → main → gradle-ic → gradle → gradle-project
2. gradle-project → gradle → gradle-ic → main → candidate
3. candidate → main → gradle-ic → gradle → gradle-project
4. gradle-project → gradle → gradle-ic → main → candidate
5. candidate → main → gradle-ic → gradle → gradle-project

| Case | gradle-project | gradle | gradle-ic | main | candidate |
|---|---|---|---|---|---|
| middle-statements | 24.145 / 23.106 / 23.404 / 24.615 / 25.486 | 24.529 / 23.471 / 23.840 / 23.656 / 25.573 | 11.076 / 11.452 / 10.742 / 10.707 / 11.625 | 20.961 / 20.259 / 19.341 / 19.788 / 18.337 | 9.198 / 7.787 / 8.758 / 8.318 / 8.357 |
| low-statements | 2.330 / 2.282 / 2.270 / 2.414 / 2.365 | 2.196 / 2.682 / 2.151 / 2.101 / 2.267 | 1.732 / 1.900 / 1.733 / 1.728 / 1.831 | 5.689 / 5.482 / 5.470 / 5.383 / 5.176 | 3.162 / 2.866 / 3.120 / 3.202 / 3.098 |
| compose-call | 6.940 / 6.615 / 6.761 / 6.654 / 7.040 | 7.058 / 6.996 / 6.725 / 6.686 / 7.270 | 4.178 / 4.101 / 3.725 / 3.650 / 4.505 | 13.107 / 12.540 / 12.531 / 12.669 / 12.931 | 4.217 / 4.194 / 4.162 / 4.387 / 3.986 |
| compose-call-annotated | 6.565 / 6.925 / 6.449 / 6.248 / 6.770 | 5.809 / 6.126 / 5.850 / 6.052 / 6.082 | 3.391 / 3.368 / 3.166 / 3.314 / 3.151 | 6.976 / 6.822 / 6.642 / 7.254 / 6.720 | 3.104 / 3.025 / 3.128 / 2.756 / 2.974 |
| middle-statements-annotated | 14.649 / 14.284 / 14.363 / 14.295 / 15.005 | 14.235 / 14.342 / 14.806 / 13.452 / 14.910 | 7.798 / 7.851 / 7.665 / 7.673 / 8.286 | 10.949 / 10.720 / 10.332 / 10.728 / 10.916 | 4.679 / 5.214 / 5.004 / 4.731 / 4.933 |
| middle-function | 12.303 / 12.302 / 12.304 / 11.892 / 13.136 | 11.519 / 12.742 / 12.046 / 11.489 / 12.580 | 7.028 / 7.357 / 6.974 / 6.756 / 7.719 | 8.594 / 8.698 / 8.338 / 8.181 / 8.376 | 4.163 / 3.902 / 4.225 / 4.109 / 4.286 |
| middle-function-annotated | 10.934 / 11.219 / 10.956 / 11.104 / 11.711 | 10.941 / 10.617 / 11.367 / 10.239 / 11.781 | 6.657 / 6.656 / 6.256 / 5.988 / 6.547 | 8.064 / 8.217 / 7.852 / 7.520 / 7.724 | 3.830 / 3.596 / 3.810 / 3.451 / 4.207 |
| app-statements-annotated | 2.928 / 3.139 / 2.890 / 3.186 / 3.336 | 2.871 / 2.780 / 2.881 / 2.814 / 3.048 | 3.281 / 3.221 / 3.000 / 3.029 / 3.111 | 1.329 / 1.533 / 1.505 / 1.317 / 1.459 | 1.769 / 1.368 / 1.415 / 1.302 / 1.399 |
| low-statements-annotated | 2.347 / 2.348 / 2.181 / 2.338 / 2.484 | 1.958 / 2.077 / 1.983 / 2.133 / 2.240 | 1.810 / 2.096 / 1.729 / 1.741 / 1.847 | 2.395 / 2.655 / 2.668 / 2.276 / 1.930 | 0.796 / 0.844 / 0.869 / 0.797 / 0.906 |
| app-statements | 4.058 / 3.956 / 4.003 / 4.505 / 4.082 | 3.372 / 3.460 / 3.590 / 3.595 / 3.806 | 4.209 / 3.929 / 4.138 / 3.991 / 4.185 | 1.797 / 1.842 / 1.449 / 1.711 / 1.884 | 1.939 / 1.666 / 1.573 / 1.714 / 1.909 |
| app-function-annotated | 2.857 / 2.855 / 2.813 / 3.065 / 2.929 | 2.553 / 2.683 / 2.489 / 2.647 / 2.674 | 3.146 / 2.883 / 2.776 / 2.967 / 3.077 | 1.529 / 1.216 / 1.138 / 1.196 / 1.311 | 1.216 / 1.117 / 1.212 / 1.082 / 1.243 |
| app-function | 2.850 / 2.896 / 3.140 / 3.057 / 3.338 | 2.757 / 2.841 / 2.853 / 2.646 / 2.997 | 2.816 / 3.181 / 3.095 / 3.003 / 3.146 | 1.631 / 1.344 / 1.154 / 1.434 / 1.278 | 1.416 / 1.179 / 1.305 / 1.372 / 1.202 |
| low-function | 2.681 / 2.885 / 2.640 / 2.678 / 2.793 | 2.210 / 2.289 / 2.300 / 2.274 / 2.471 | 2.380 / 2.439 / 2.596 / 2.520 / 2.456 | 8.069 / 7.937 / 7.803 / 7.944 / 8.136 | 0.912 / 0.797 / 0.997 / 0.978 / 0.933 |
| low-function-annotated | 2.662 / 2.580 / 2.711 / 2.606 / 2.936 | 2.311 / 2.399 / 2.210 / 2.237 / 2.345 | 2.321 / 2.345 / 2.180 / 2.225 / 2.373 | 7.321 / 6.857 / 7.065 / 6.848 / 6.753 | 0.820 / 0.845 / 0.805 / 0.851 / 0.871 |

</details>

## Earlier screens

The first version threw away the compiler state of a skipped consumer.
After changing dependencies it recompiled the whole target, including
when adding unused functions below it. On later edits the compiler now
receives the ordered snapshots from the actual previous compile.

The second version guarded interface delegation too conservatively.
Even unchanged generated Compose properties delegated to `lazy` blocked
the faster path. The engine now checks that the generated files are
unchanged. The earlier HomeSafe screen also exposed false positives on
ordinary uses of Kotlin's soft keyword `by`. These are screening data.

### KotlinConf · 4 CPUs · [run 52961726409](https://github.com/aglose/tandoor/actions/runs/52961726409)

Baseline `b0dbc86`, candidate `78c5fc4`. Gradle used `project` after these three fresh edits for each heap setting.

project 2.77, 2.21, 2.19 s | 6g 2.33, 2.17, 2.35 s

gradle peaked at 3765 MiB and left at least 10956 MiB available.
gradle-ic peaked at 3499 MiB and left at least 11200 MiB available.
main peaked at 2726 MiB and left at least 11981 MiB available.
candidate peaked at 2724 MiB and left at least 11975 MiB available.

| Case | gradle | gradle-ic | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|---:|
| middle-statements | 17.68 (17.13–18.11) | 8.13 (7.81–8.14) | 14.30 (13.81–14.63) | 15.33 (5.68–15.62) | +11.27 |
| low-function | 1.87 (1.77–1.91) | 1.60 (1.54–1.72) | 5.60 (5.20–6.63) | 7.79 (6.96–9.18) | +6.99 |
| low-function-annotated | 1.83 (1.76–1.89) | 1.53 (1.40–1.76) | 5.91 (5.42–6.14) | 6.98 (5.59–7.14) | +6.22 |
| low-statements | 1.67 (1.58–1.79) | 1.28 (1.26–1.32) | 4.33 (4.20–4.64) | 2.58 (2.50–2.63) | +1.94 |
| compose-call | 5.05 (4.64–5.68) | 2.98 (2.75–3.29) | 9.27 (9.19–9.53) | 3.32 (3.26–3.48) | +1.83 |
| compose-call-annotated | 4.51 (4.23–4.61) | 2.37 (2.33–2.39) | 6.02 (5.20–6.07) | 1.82 (1.64–1.84) | +0.64 |
| middle-function | 9.49 (8.17–9.97) | 5.23 (4.93–5.42) | 5.85 (5.75–6.92) | 2.55 (2.26–2.88) | -0.06 |
| low-statements-annotated | 1.63 (1.60–1.67) | 1.25 (1.23–1.27) | 1.69 (1.37–1.70) | 0.517 (0.505–0.552) | -0.11 |
| app-statements-annotated | 2.29 (2.13–2.32) | 2.16 (2.10–2.28) | 0.844 (0.813–0.904) | 0.889 (0.861–0.926) | -0.19 |
| middle-function-annotated | 8.33 (7.57–8.81) | 4.49 (4.32–4.74) | 5.15 (5.05–6.75) | 2.03 (1.94–2.83) | -0.21 |
| middle-statements-annotated | 11.29 (10.66–11.73) | 5.70 (5.50–5.98) | 7.81 (7.69–8.80) | 2.62 (2.49–3.39) | -0.23 |
| app-function-annotated | 2.03 (1.98–2.16) | 2.05 (2.04–2.12) | 0.739 (0.706–0.781) | 0.776 (0.723–0.795) | -0.24 |
| app-function | 2.14 (2.09–2.33) | 2.21 (2.15–2.25) | 0.826 (0.797–0.860) | 0.807 (0.753–0.850) | -0.26 |
| app-statements | 2.87 (2.74–2.99) | 2.85 (2.68–2.98) | 1.14 (1.07–1.15) | 1.10 (1.04–1.19) | -0.33 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. gradle → gradle-ic → main → candidate
2. candidate → main → gradle-ic → gradle
3. gradle → gradle-ic → main → candidate
4. candidate → main → gradle-ic → gradle
5. gradle → gradle-ic → main → candidate

| Case | gradle | gradle-ic | main | candidate |
|---|---|---|---|---|
| middle-statements | 17.685 / 17.746 / 18.112 / 17.217 / 17.128 | 8.137 / 7.811 / 7.971 / 8.138 / 8.127 | 14.297 / 14.119 / 14.627 / 13.815 / 14.533 | 5.676 / 15.612 / 15.329 / 15.616 / 14.950 |
| low-function | 1.868 / 1.883 / 1.766 / 1.906 / 1.861 | 1.725 / 1.537 / 1.588 / 1.595 / 1.668 | 6.626 / 5.459 / 5.749 / 5.599 / 5.200 | 9.182 / 6.957 / 7.392 / 7.787 / 8.401 |
| low-function-annotated | 1.891 / 1.765 / 1.785 / 1.837 / 1.829 | 1.397 / 1.527 / 1.523 / 1.650 / 1.762 | 6.143 / 6.005 / 5.710 / 5.915 / 5.417 | 6.983 / 7.141 / 6.268 / 5.593 / 7.118 |
| low-statements | 1.579 / 1.668 / 1.671 / 1.793 / 1.669 | 1.319 / 1.257 / 1.264 / 1.290 / 1.280 | 4.199 / 4.211 / 4.643 / 4.338 / 4.335 | 2.583 / 2.502 / 2.616 / 2.574 / 2.627 |
| compose-call | 4.644 / 5.293 / 4.914 / 5.684 / 5.048 | 2.749 / 3.102 / 2.984 / 2.787 / 3.288 | 9.194 / 9.402 / 9.210 / 9.265 / 9.534 | 3.478 / 3.264 / 3.322 / 3.321 / 3.357 |
| compose-call-annotated | 4.330 / 4.228 / 4.609 / 4.528 / 4.509 | 2.366 / 2.325 / 2.368 / 2.395 / 2.353 | 6.069 / 5.336 / 6.017 / 6.062 / 5.204 | 1.644 / 1.836 / 1.727 / 1.822 / 1.825 |
| middle-function | 9.159 / 9.488 / 8.166 / 9.971 / 9.885 | 4.932 / 5.319 / 5.235 / 5.417 / 5.031 | 5.767 / 5.754 / 6.923 / 5.897 / 5.849 | 2.880 / 2.262 / 2.555 / 2.454 / 2.727 |
| low-statements-annotated | 1.612 / 1.630 / 1.673 / 1.599 / 1.634 | 1.227 / 1.253 / 1.237 / 1.261 / 1.273 | 1.689 / 1.572 / 1.372 / 1.700 / 1.689 | 0.505 / 0.517 / 0.507 / 0.535 / 0.552 |
| app-statements-annotated | 2.318 / 2.307 / 2.134 / 2.291 / 2.151 | 2.101 / 2.254 / 2.143 / 2.281 / 2.164 | 0.844 / 0.813 / 0.904 / 0.838 / 0.887 | 0.881 / 0.861 / 0.902 / 0.889 / 0.926 |
| middle-function-annotated | 7.888 / 8.745 / 8.815 / 7.569 / 8.331 | 4.320 / 4.480 / 4.494 / 4.547 / 4.739 | 5.154 / 5.083 / 5.051 / 6.748 / 6.301 | 2.830 / 2.034 / 1.997 / 2.440 / 1.944 |
| middle-statements-annotated | 11.291 / 11.162 / 11.565 / 11.732 / 10.661 | 5.524 / 5.699 / 5.985 / 5.844 / 5.504 | 7.756 / 7.814 / 8.796 / 8.216 / 7.687 | 3.390 / 2.939 / 2.618 / 2.549 / 2.487 |
| app-function-annotated | 2.051 / 2.031 / 1.978 / 2.031 / 2.158 | 2.045 / 2.045 / 2.090 / 2.119 / 2.041 | 0.745 / 0.706 / 0.781 / 0.739 / 0.732 | 0.723 / 0.776 / 0.782 / 0.795 / 0.739 |
| app-function | 2.094 / 2.126 / 2.137 / 2.334 / 2.165 | 2.213 / 2.189 / 2.216 / 2.251 / 2.148 | 0.826 / 0.797 / 0.860 / 0.850 / 0.801 | 0.780 / 0.753 / 0.837 / 0.850 / 0.807 |
| app-statements | 2.986 / 2.740 / 2.798 / 2.887 / 2.868 | 2.985 / 2.854 / 2.804 / 2.973 / 2.677 | 1.150 / 1.079 / 1.070 / 1.138 / 1.155 | 1.188 / 1.048 / 1.042 / 1.097 / 1.141 |

</details>

### KotlinConf · 4 CPUs · [run 52971054949](https://github.com/aglose/tandoor/actions/runs/52971054949)

Baseline `0712f0c`, candidate `7cf92ef`. Gradle used `project` after these three fresh edits for each heap setting.

project 3.02, 2.39, 2.20 s | 6g 2.61, 2.26, 2.66 s

gradle peaked at 3752 MiB and left at least 11229 MiB available.
gradle-ic peaked at 3583 MiB and left at least 11378 MiB available.
main peaked at 2455 MiB and left at least 12536 MiB available.
candidate peaked at 2557 MiB and left at least 12442 MiB available.

| Case | gradle | gradle-ic | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|---:|
| middle-statements | 19.30 (18.77–20.00) | 8.70 (8.45–9.27) | 15.36 (15.17–15.79) | 15.56 (15.01–16.45) | +11.21 |
| compose-call | 6.00 (5.88–6.34) | 3.53 (3.39–3.80) | 10.47 (10.12–11.04) | 12.85 (12.06–13.06) | +11.08 |
| middle-statements-annotated | 11.76 (11.66–12.25) | 6.15 (5.88–6.65) | 8.29 (7.93–9.50) | 8.96 (8.64–9.30) | +5.88 |
| low-function-annotated | 2.07 (2.02–2.13) | 1.77 (1.62–1.87) | 6.53 (5.86–6.97) | 5.95 (5.42–6.30) | +5.07 |
| low-function | 2.08 (1.93–2.20) | 1.80 (1.67–1.91) | 6.90 (5.91–7.27) | 5.68 (5.38–6.40) | +4.78 |
| compose-call-annotated | 5.18 (5.08–5.40) | 2.69 (2.53–2.80) | 6.31 (6.01–6.66) | 6.11 (5.68–6.27) | +4.76 |
| middle-function | 10.14 (9.64–11.56) | 5.82 (5.60–6.02) | 7.52 (7.10–7.70) | 7.44 (6.37–7.63) | +4.53 |
| middle-function-annotated | 9.34 (9.09–9.61) | 5.20 (4.99–5.35) | 6.31 (5.95–7.00) | 6.97 (6.35–7.08) | +4.37 |
| low-statements | 1.93 (1.76–1.95) | 1.38 (1.33–1.43) | 4.94 (4.84–5.11) | 3.00 (2.99–3.20) | +2.31 |
| low-statements-annotated | 1.87 (1.82–1.93) | 1.41 (1.34–1.59) | 1.91 (1.63–1.94) | 0.743 (0.701–0.815) | +0.04 |
| app-function-annotated | 2.31 (2.28–2.33) | 2.25 (2.11–2.35) | 1.07 (0.973–1.13) | 1.06 (1.01–1.08) | -0.07 |
| app-statements-annotated | 2.54 (2.45–2.60) | 2.52 (2.42–2.57) | 1.23 (1.13–1.26) | 1.14 (1.09–1.21) | -0.12 |
| app-statements | 3.07 (2.95–3.32) | 3.21 (2.92–3.28) | 1.47 (1.37–1.63) | 1.38 (1.35–1.61) | -0.16 |
| app-function | 2.49 (2.45–2.67) | 2.60 (2.39–2.64) | 1.03 (0.979–1.14) | 1.04 (1.00–1.12) | -0.21 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. gradle → gradle-ic → main → candidate
2. candidate → main → gradle-ic → gradle
3. gradle → gradle-ic → main → candidate
4. candidate → main → gradle-ic → gradle
5. gradle → gradle-ic → main → candidate

| Case | gradle | gradle-ic | main | candidate |
|---|---|---|---|---|
| middle-statements | 19.296 / 19.997 / 19.589 / 18.773 / 19.097 | 8.701 / 9.271 / 8.699 / 9.022 / 8.451 | 15.361 / 15.574 / 15.794 / 15.166 / 15.181 | 15.834 / 15.564 / 15.492 / 16.450 / 15.010 |
| compose-call | 5.884 / 6.341 / 5.999 / 5.970 / 6.051 | 3.526 / 3.800 / 3.387 / 3.475 / 3.569 | 10.468 / 11.039 / 10.628 / 10.116 / 10.127 | 12.064 / 13.058 / 12.456 / 12.845 / 12.970 |
| middle-statements-annotated | 11.815 / 12.246 / 11.763 / 11.658 / 11.716 | 5.876 / 6.652 / 6.569 / 5.949 / 6.147 | 8.293 / 8.151 / 9.505 / 7.925 / 8.429 | 9.229 / 8.637 / 8.758 / 9.298 / 8.956 |
| low-function-annotated | 2.065 / 2.092 / 2.133 / 2.038 / 2.020 | 1.625 / 1.778 / 1.727 / 1.770 / 1.871 | 5.861 / 5.943 / 6.971 / 6.528 / 6.721 | 5.953 / 6.296 / 5.697 / 6.143 / 5.415 |
| low-function | 1.937 / 1.929 / 2.109 / 2.076 / 2.197 | 1.669 / 1.771 / 1.796 / 1.870 / 1.912 | 6.741 / 7.272 / 5.911 / 6.897 / 7.209 | 6.402 / 6.099 / 5.676 / 5.385 / 5.464 |
| compose-call-annotated | 5.396 / 5.132 / 5.183 / 5.078 / 5.337 | 2.804 / 2.531 / 2.785 / 2.694 / 2.659 | 6.662 / 6.626 / 6.314 / 6.007 / 6.276 | 5.683 / 6.265 / 6.111 / 6.206 / 5.934 |
| middle-function | 10.136 / 11.558 / 10.099 / 10.819 / 9.640 | 5.598 / 6.016 / 5.962 / 5.753 / 5.819 | 7.332 / 7.522 / 7.695 / 7.098 / 7.532 | 6.469 / 7.628 / 7.435 / 6.366 / 7.515 |
| middle-function-annotated | 9.089 / 9.606 / 9.338 / 9.170 / 9.592 | 5.189 / 5.202 / 5.355 / 4.994 / 5.251 | 7.002 / 5.948 / 6.901 / 6.306 / 6.132 | 6.974 / 6.825 / 7.080 / 7.006 / 6.347 |
| low-statements | 1.919 / 1.943 / 1.760 / 1.947 / 1.934 | 1.345 / 1.429 / 1.333 / 1.377 / 1.404 | 4.845 / 4.983 / 5.112 / 4.842 / 4.937 | 2.991 / 3.011 / 2.993 / 3.199 / 3.003 |
| low-statements-annotated | 1.904 / 1.823 / 1.819 / 1.931 / 1.865 | 1.363 / 1.587 / 1.340 / 1.405 / 1.494 | 1.899 / 1.909 / 1.628 / 1.938 / 1.919 | 0.743 / 0.701 / 0.724 / 0.815 / 0.793 |
| app-function-annotated | 2.307 / 2.309 / 2.283 / 2.314 / 2.330 | 2.255 / 2.351 / 2.112 / 2.252 / 2.216 | 0.978 / 0.973 / 1.089 / 1.065 / 1.129 | 1.013 / 1.075 / 1.056 / 1.030 / 1.076 |
| app-statements-annotated | 2.598 / 2.551 / 2.503 / 2.445 / 2.543 | 2.548 / 2.523 / 2.483 / 2.573 / 2.418 | 1.232 / 1.128 / 1.228 / 1.139 / 1.261 | 1.207 / 1.111 / 1.139 / 1.086 / 1.199 |
| app-statements | 3.321 / 3.324 / 2.991 / 2.954 / 3.067 | 3.212 / 3.277 / 3.054 / 2.917 / 3.217 | 1.634 / 1.474 / 1.452 / 1.369 / 1.473 | 1.612 / 1.376 / 1.350 / 1.377 / 1.473 |
| app-function | 2.459 / 2.665 / 2.494 / 2.531 / 2.453 | 2.387 / 2.638 / 2.609 / 2.604 / 2.555 | 1.141 / 1.104 / 0.979 / 1.012 / 1.035 | 1.042 / 1.010 / 1.118 / 1.005 / 1.124 |

</details>

### HomeSafe · 4 CPUs · [run 52975579316](https://github.com/aglose/tandoor/actions/runs/52975579316)

Baseline `0712f0c`, candidate `7cf92ef`. Gradle used `6g` after these three fresh edits for each heap setting.

project 3.88, 3.46, 3.24 s | 6g 3.49, 3.40, 2.84 s


| Case | gradle-project | gradle | gradle-ic | main | candidate | Seconds above half |
|---|---:|---:|---:|---:|---:|---:|
| middle-statements | 35.09 (34.09–36.10) | 34.86 (34.25–35.99) | 14.38 (14.21–14.76) | 30.57 (29.99–30.67) | 30.50 (30.33–31.29) | +23.30 |
| compose-call | 16.00 (15.06–16.17) | 15.80 (15.41–16.25) | 10.11 (9.85–10.32) | 17.73 (14.67–25.14) | 18.90 (15.44–25.33) | +13.84 |
| low-statements | 9.86 (9.36–10.61) | 9.56 (8.99–9.99) | 6.54 (6.20–6.68) | 13.12 (12.91–13.65) | 13.08 (12.74–13.59) | +9.82 |
| middle-statements-annotated | 21.78 (21.71–21.86) | 21.63 (20.48–22.38) | 11.21 (10.79–11.44) | 13.62 (12.75–14.48) | 14.17 (12.57–14.81) | +8.56 |
| compose-call-annotated | 15.26 (15.08–15.86) | 14.78 (14.13–15.08) | 9.30 (9.06–9.61) | 11.04 (8.55–14.86) | 10.91 (8.80–14.37) | +6.26 |
| middle-function-annotated | 19.17 (18.45–19.45) | 18.15 (17.75–19.22) | 11.12 (10.90–11.21) | 9.83 (9.12–10.87) | 10.19 (8.69–10.45) | +4.63 |
| middle-function | 21.35 (20.15–21.56) | 20.07 (19.35–20.69) | 12.85 (12.52–13.20) | 11.11 (9.73–11.26) | 10.77 (10.37–11.73) | +4.34 |
| low-statements-annotated | 9.92 (9.69–10.18) | 9.52 (8.93–9.63) | 6.55 (6.17–6.73) | 6.75 (6.67–6.86) | 7.05 (6.86–7.20) | +3.77 |
| low-function | 11.06 (10.71–11.66) | 11.48 (10.65–11.82) | 8.71 (8.52–8.82) | 5.42 (5.01–5.80) | 5.31 (5.12–5.57) | +0.95 |
| low-function-annotated | 11.27 (10.87–11.66) | 10.83 (10.24–11.39) | 8.74 (8.31–8.79) | 4.85 (4.46–5.17) | 4.94 (4.69–5.45) | +0.57 |
| app-function-annotated | 3.22 (3.20–3.37) | 3.00 (2.81–3.16) | 3.24 (3.15–3.44) | 0.871 (0.764–1.00) | 0.899 (0.763–0.956) | -0.60 |
| app-statements-annotated | 3.57 (3.36–3.87) | 3.18 (3.12–3.44) | 3.41 (3.40–3.56) | 0.921 (0.876–0.946) | 0.950 (0.801–1.03) | -0.64 |
| app-statements | 3.83 (3.71–3.98) | 3.56 (3.44–3.65) | 3.85 (3.64–3.94) | 1.07 (1.03–1.40) | 1.12 (1.08–1.34) | -0.66 |
| app-function | 4.00 (3.51–4.06) | 3.60 (3.35–3.95) | 3.81 (3.76–3.87) | 1.02 (0.956–1.07) | 1.09 (0.936–1.12) | -0.72 |

<details>
<summary>All five sessions in seconds, including losses</summary>

1. gradle-project → gradle → gradle-ic → main → candidate
2. candidate → main → gradle-ic → gradle → gradle-project
3. gradle-project → gradle → gradle-ic → main → candidate
4. candidate → main → gradle-ic → gradle → gradle-project
5. gradle-project → gradle → gradle-ic → main → candidate

| Case | gradle-project | gradle | gradle-ic | main | candidate |
|---|---|---|---|---|---|
| middle-statements | 34.955 / 34.086 / 36.097 / 36.018 / 35.092 | 35.977 / 34.858 / 35.989 / 34.252 / 34.743 | 14.758 / 14.384 / 14.476 / 14.238 / 14.209 | 30.672 / 29.993 / 30.568 / 30.336 / 30.599 | 30.328 / 30.780 / 30.337 / 31.290 / 30.497 |
| compose-call | 16.161 / 15.444 / 16.166 / 16.003 / 15.062 | 15.802 / 15.414 / 15.880 / 16.254 / 15.482 | 9.854 / 9.908 / 10.110 / 10.322 / 10.314 | 25.140 / 17.726 / 23.895 / 16.797 / 14.666 | 25.329 / 18.897 / 18.128 / 19.535 / 15.439 |
| low-statements | 10.606 / 9.364 / 9.830 / 9.858 / 10.360 | 9.661 / 9.562 / 9.430 / 9.993 / 8.995 | 6.195 / 6.685 / 6.613 / 6.356 / 6.536 | 13.645 / 13.495 / 13.120 / 12.959 / 12.911 | 13.588 / 13.585 / 12.903 / 13.084 / 12.740 |
| middle-statements-annotated | 21.714 / 21.834 / 21.864 / 21.782 / 21.732 | 22.379 / 21.631 / 21.761 / 21.004 / 20.481 | 11.004 / 10.792 / 11.445 / 11.209 / 11.329 | 13.174 / 12.755 / 13.622 / 13.679 / 14.484 | 12.569 / 14.166 / 14.385 / 13.601 / 14.815 |
| compose-call-annotated | 15.257 / 15.187 / 15.296 / 15.860 / 15.079 | 14.844 / 14.127 / 14.178 / 14.779 / 15.085 | 9.174 / 9.466 / 9.301 / 9.062 / 9.612 | 14.601 / 11.036 / 14.863 / 8.552 / 8.752 | 14.366 / 11.304 / 10.891 / 10.912 / 8.801 |
| middle-function-annotated | 19.446 / 19.403 / 18.453 / 19.173 / 18.632 | 19.224 / 18.565 / 17.852 / 18.147 / 17.745 | 10.900 / 11.121 / 10.913 / 11.118 / 11.207 | 9.397 / 9.831 / 9.116 / 9.847 / 10.867 | 8.693 / 10.335 / 9.924 / 10.187 / 10.451 |
| middle-function | 21.560 / 21.072 / 21.355 / 21.487 / 20.152 | 19.745 / 20.149 / 20.067 / 19.349 / 20.687 | 12.708 / 12.853 / 12.520 / 12.887 / 13.205 | 9.731 / 11.114 / 11.260 / 10.937 / 11.193 | 10.770 / 10.634 / 10.375 / 11.728 / 11.509 |
| low-statements-annotated | 9.918 / 10.177 / 9.918 / 10.076 / 9.687 | 9.634 / 9.564 / 9.521 / 9.468 / 8.934 | 6.730 / 6.168 / 6.613 / 6.527 / 6.547 | 6.686 / 6.862 / 6.808 / 6.747 / 6.667 | 6.862 / 7.047 / 6.917 / 7.073 / 7.197 |
| low-function | 11.525 / 11.059 / 11.662 / 10.713 / 11.060 | 11.824 / 11.646 / 10.652 / 11.472 / 11.482 | 8.713 / 8.822 / 8.519 / 8.664 / 8.805 | 5.010 / 5.511 / 5.213 / 5.423 / 5.804 | 5.121 / 5.569 / 5.573 / 5.308 / 5.257 |
| low-function-annotated | 11.186 / 11.272 / 11.660 / 11.399 / 10.869 | 10.945 / 10.514 / 10.237 / 11.389 / 10.829 | 8.792 / 8.311 / 8.632 / 8.739 / 8.764 | 4.854 / 5.169 / 4.989 / 4.460 / 4.738 | 5.448 / 4.927 / 4.942 / 4.687 / 5.305 |
| app-function-annotated | 3.201 / 3.261 / 3.366 / 3.213 / 3.219 | 3.082 / 2.808 / 2.998 / 3.000 / 3.163 | 3.444 / 3.204 / 3.153 / 3.242 / 3.237 | 0.764 / 0.871 / 1.003 / 0.968 / 0.853 | 0.763 / 0.899 / 0.956 / 0.948 / 0.870 |
| app-statements-annotated | 3.357 / 3.481 / 3.574 / 3.850 / 3.869 | 3.146 / 3.196 / 3.436 / 3.180 / 3.115 | 3.446 / 3.413 / 3.562 / 3.406 / 3.396 | 0.946 / 0.876 / 0.900 / 0.921 / 0.943 | 0.801 / 0.864 / 0.950 / 0.977 / 1.032 |
| app-statements | 3.848 / 3.713 / 3.812 / 3.978 / 3.831 | 3.627 / 3.438 / 3.653 / 3.546 / 3.560 | 3.854 / 3.637 / 3.643 / 3.874 / 3.937 | 1.400 / 1.028 / 1.068 / 1.063 / 1.098 | 1.339 / 1.094 / 1.080 / 1.120 / 1.160 |
| app-function | 3.507 / 4.004 / 3.881 / 3.995 / 4.065 | 3.350 / 3.558 / 3.954 / 3.747 / 3.603 | 3.758 / 3.846 / 3.870 / 3.759 / 3.814 | 1.018 / 0.956 / 1.026 / 0.975 / 1.070 | 0.936 / 1.066 / 1.108 / 1.119 / 1.085 |

</details>
