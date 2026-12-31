# Repeated Compose edits across Android server restarts

On the hosted KotlinConf migration, changing the header preview string
took 10.36 s on main and 2.36 s with a checked reference on disk.
Gradle took 5.35 s. The new median was 44% of Gradle's time on four CPUs.
With two CPUs and 8 GiB the median fell from 11.38 to 2.96 s, 51% of
Gradle's 5.83 s. That missed the half-time target by 0.05 s.

The first edit still needed a whole compilation on both machines
(10.01 and 11.58 s). Later edits to the same file took 2.32–2.40 and
2.56–3.11 s despite restarting the server between rounds. On the
constrained runner, median Kotlin work took 1.68 s, dexing 1.01 s and
APK assembly 0.25 s. Changes outside the [supported string edits](../../KMP.md#repeated-edits-to-a-shared-string)
still need the usual compiler checks.

## Method and limitations

The [local editing race](https://github.com/aglose/tandoor/pull/130)
at `ff55c7b` compared main `438a8a0` and candidate `a775592`. Each
runner ran five short sessions per tool. The first ran Gradle, main,
candidate in odd rounds and reversed that order in even rounds. The
second started with the candidate and imposed a CPU quota of two
processors and a memory limit of 8 GiB without swap. Available memory
is for the whole host. RSS sums sampled processes every 250 ms and
can count shared pages twice. Every signed APK matched across binaries
and each cumulative set of edits matched a fresh offline whole build.

Median total time for the 15 timed commands fell from 50.60 to 42.05 s
on four CPUs and 56.23 to 49.60 s with the smaller budget. Some short
cases lost time. Restart increased by 9 and 12 ms. Branch return on the
smaller runner rose from 0.32 to 0.35 s. These commands also precede
the first Compose edit in round one. The measurements do not isolate
the cause. The smaller runner's peak sampled RSS rose by 22 MiB to
2,410 MiB. The reference also uses local disk space.

The earlier version kept references even for modules without Compose.
The [four-CPU screen](https://github.com/aglose/tandoor/actions/runs/52938797937)
and [constrained repeat](https://github.com/aglose/tandoor/actions/runs/52943864448)
showed slower low-module signature changes (7.70 to 8.67 s and 8.39 to
9.60 s). The narrower version kept the Compose gain and reduced the
paired change on that signature case to +1.1% and +1.9%.

## Measurements

Times are median seconds (minimum–maximum). Gap is candidate time minus
half of Gradle's time. Paired change is the median percentage change
between Tandoor versions within rounds. Expand for all five pairs.

### [KotlinConf](https://github.com/aglose/tandoor/actions/runs/52949847104) (4 CPUs)

Gradle used the project settings. Peak RSS was 3749 / 2470 / 2443 MiB in column order. The host had at least 10933 MiB available.

| Case | Gradle | Main | Candidate | Gap | Paired change |
|---|---:|---:|---:|---:|---:|
| middle-body | 18.75 (18.21–18.80) | 14.83 (14.75–15.13) | 15.07 (14.50–15.24) | +5.69 | +0.4% |
| low-body | 2.06 (1.98–2.12) | 4.32 (4.03–4.47) | 4.35 (4.20–4.39) | +3.32 | +1.1% |
| middle-signature | 12.81 (11.36–13.13) | 8.95 (8.45–9.28) | 8.81 (7.89–9.24) | +2.40 | -5.0% |
| low-signature | 9.94 (9.24–10.34) | 7.48 (6.53–8.21) | 7.23 (6.59–8.06) | +2.26 | +1.1% |
| manifest | 1.22 (1.19–1.25) | 0.48 (0.47–0.51) | 0.47 (0.46–0.48) | -0.13 | -2.1% |
| compose | 5.35 (4.80–5.65) | 10.36 (10.11–10.65) | 2.36 (2.32–10.01) | -0.31 | -77.1% |
| test | 2.09 (2.07–2.12) | 0.73 (0.68–0.77) | 0.73 (0.71–0.82) | -0.32 | +6.9% |
| undo | 0.99 (0.97–1.06) | 0.13 (0.13–0.14) | 0.13 (0.12–0.14) | -0.37 | -2.8% |
| app-body | 2.89 (2.85–2.93) | 1.08 (1.05–1.10) | 1.06 (1.04–1.10) | -0.38 | -0.9% |
| branch | 1.04 (0.92–1.05) | 0.13 (0.12–0.14) | 0.13 (0.12–0.14) | -0.39 | +8.7% |
| new-resource | 1.93 (1.86–1.98) | 0.56 (0.56–0.60) | 0.57 (0.55–0.60) | -0.39 | +0.4% |
| unchanged | 0.90 (0.87–0.92) | 0.02 (0.02–0.02) | 0.02 (0.02–0.02) | -0.43 | +1.3% |
| app-signature | 3.26 (3.04–3.53) | 1.19 (1.17–1.26) | 1.16 (0.96–1.36) | -0.47 | -8.2% |
| value | 1.57 (1.54–1.59) | 0.27 (0.26–0.30) | 0.26 (0.26–0.28) | -0.52 | -4.0% |
| restart | 6.93 (6.53–7.18) | 0.05 (0.05–0.05) | 0.06 (0.06–0.06) | -3.40 | +17.0% |

<details><summary>All five rounds by case in seconds</summary>

| Case | Gradle | Main | Candidate |
|---|---|---|---|
| restart | 7.143 / 7.179 / 6.926 / 6.530 / 6.823 | 0.052 / 0.054 / 0.054 / 0.053 / 0.052 | 0.061 / 0.063 / 0.064 / 0.062 / 0.060 |
| unchanged | 0.889 / 0.899 / 0.874 / 0.915 / 0.897 | 0.023 / 0.023 / 0.023 / 0.022 / 0.023 | 0.023 / 0.023 / 0.023 / 0.023 / 0.023 |
| app-body | 2.893 / 2.855 / 2.855 / 2.891 / 2.925 | 1.089 / 1.081 / 1.046 / 1.098 / 1.047 | 1.096 / 1.063 / 1.059 / 1.069 / 1.038 |
| undo | 0.995 / 0.990 / 0.973 / 1.015 / 1.056 | 0.139 / 0.129 / 0.127 / 0.132 / 0.126 | 0.125 / 0.132 / 0.137 / 0.128 / 0.120 |
| branch | 0.967 / 0.915 / 1.042 / 1.054 / 1.045 | 0.138 / 0.129 / 0.120 / 0.118 / 0.134 | 0.122 / 0.142 / 0.133 / 0.129 / 0.138 |
| middle-body | 18.210 / 18.515 / 18.746 / 18.800 / 18.786 | 14.999 / 14.748 / 14.831 / 14.820 / 15.133 | 15.065 / 15.242 / 14.500 / 15.174 / 14.560 |
| low-body | 2.123 / 2.078 / 2.008 / 1.980 / 2.062 | 4.470 / 4.368 / 4.309 / 4.318 / 4.033 | 4.197 / 4.354 / 4.358 / 4.390 / 4.234 |
| app-signature | 3.248 / 3.043 / 3.313 / 3.260 / 3.525 | 1.192 / 1.177 / 1.262 / 1.202 / 1.168 | 1.362 / 1.220 / 1.159 / 1.043 / 0.956 |
| middle-signature | 11.356 / 13.134 / 12.812 / 12.205 / 12.899 | 8.577 / 9.277 / 8.445 / 9.098 / 8.947 | 7.887 / 8.811 / 8.912 / 9.236 / 8.400 |
| low-signature | 9.939 / 9.348 / 9.236 / 9.965 / 10.345 | 7.148 / 8.214 / 6.527 / 7.970 / 7.484 | 7.256 / 6.593 / 7.049 / 8.057 / 7.230 |
| compose | 5.649 / 4.800 / 4.853 / 5.608 / 5.352 | 10.646 / 10.580 / 10.315 / 10.355 / 10.113 | 10.006 / 2.361 / 2.401 / 2.340 / 2.321 |
| value | 1.570 / 1.541 / 1.570 / 1.550 / 1.588 | 0.280 / 0.272 / 0.300 / 0.262 / 0.257 | 0.262 / 0.262 / 0.264 / 0.267 / 0.283 |
| new-resource | 1.926 / 1.856 / 1.934 / 1.976 / 1.886 | 0.604 / 0.561 / 0.566 / 0.559 / 0.559 | 0.601 / 0.552 / 0.568 / 0.571 / 0.581 |
| manifest | 1.246 / 1.212 / 1.186 / 1.216 / 1.236 | 0.479 / 0.495 / 0.509 / 0.478 / 0.466 | 0.481 / 0.475 / 0.456 / 0.468 / 0.474 |
| test | 2.069 / 2.095 / 2.114 / 2.117 / 2.079 | 0.768 / 0.686 / 0.726 / 0.746 / 0.678 | 0.712 / 0.757 / 0.731 / 0.819 / 0.724 |

</details>

### [KotlinConf](https://github.com/aglose/tandoor/actions/runs/52949850169) (2 CPUs, 8 GiB)

Gradle used the project settings. Peak RSS was 4402 / 2388 / 2410 MiB in column order. The host had at least 10609 MiB available.

| Case | Gradle | Main | Candidate | Gap | Paired change |
|---|---:|---:|---:|---:|---:|
| middle-body | 21.50 (18.70–22.45) | 16.54 (15.90–17.97) | 16.91 (15.67–17.52) | +6.15 | +0.1% |
| low-body | 2.56 (2.29–2.79) | 4.82 (4.48–5.09) | 4.84 (4.41–5.22) | +3.56 | -0.3% |
| low-signature | 11.47 (9.73–12.04) | 8.28 (7.68–9.02) | 8.56 (7.78–8.81) | +2.82 | +1.9% |
| middle-signature | 13.64 (11.75–14.95) | 9.45 (8.89–10.26) | 9.12 (8.90–10.08) | +2.30 | -1.0% |
| compose | 5.83 (5.29–6.78) | 11.38 (11.06–12.56) | 2.96 (2.56–11.58) | +0.05 | -75.5% |
| manifest | 1.41 (1.29–1.52) | 0.64 (0.55–0.70) | 0.64 (0.56–0.66) | -0.07 | +1.8% |
| branch | 1.19 (1.06–1.37) | 0.32 (0.30–0.35) | 0.35 (0.32–0.38) | -0.25 | +9.8% |
| undo | 1.20 (1.05–1.65) | 0.34 (0.32–0.39) | 0.32 (0.30–0.41) | -0.28 | -5.5% |
| app-body | 3.28 (3.15–4.03) | 1.41 (1.28–1.54) | 1.34 (1.26–1.43) | -0.30 | -3.6% |
| new-resource | 2.35 (2.08–2.42) | 0.79 (0.77–0.79) | 0.75 (0.67–0.79) | -0.42 | -2.3% |
| value | 1.80 (1.62–1.81) | 0.44 (0.43–0.47) | 0.43 (0.42–0.47) | -0.47 | -1.6% |
| unchanged | 1.04 (0.99–1.15) | 0.03 (0.03–0.04) | 0.04 (0.03–0.04) | -0.49 | +3.2% |
| test | 2.50 (2.06–3.03) | 0.71 (0.70–0.80) | 0.71 (0.68–0.80) | -0.54 | -0.2% |
| app-signature | 4.07 (3.11–4.14) | 1.44 (1.35–1.50) | 1.40 (1.27–1.43) | -0.64 | -4.5% |
| restart | 7.65 (7.49–8.72) | 0.07 (0.06–0.09) | 0.08 (0.07–0.10) | -3.74 | +18.2% |

<details><summary>All five rounds by case in seconds</summary>

| Case | Gradle | Main | Candidate |
|---|---|---|---|
| restart | 7.542 / 7.493 / 7.654 / 8.721 / 8.416 | 0.067 / 0.062 / 0.065 / 0.086 / 0.067 | 0.097 / 0.083 / 0.074 / 0.082 / 0.079 |
| unchanged | 0.991 / 1.002 / 1.043 / 1.147 / 1.051 | 0.035 / 0.033 / 0.032 / 0.035 / 0.038 | 0.035 / 0.042 / 0.035 / 0.036 / 0.036 |
| app-body | 3.189 / 3.149 / 3.281 / 4.026 / 3.575 | 1.461 / 1.414 / 1.345 / 1.539 / 1.284 | 1.401 / 1.432 / 1.298 / 1.258 / 1.341 |
| undo | 1.052 / 1.202 / 1.167 / 1.655 / 1.245 | 0.315 / 0.349 / 0.336 / 0.328 / 0.389 | 0.408 / 0.299 / 0.318 / 0.317 / 0.317 |
| branch | 1.122 / 1.059 / 1.189 / 1.370 / 1.343 | 0.297 / 0.307 / 0.323 / 0.324 / 0.349 | 0.349 / 0.316 / 0.365 / 0.325 / 0.383 |
| middle-body | 18.705 / 19.216 / 22.286 / 22.450 / 21.502 | 15.901 / 16.544 / 16.052 / 17.974 / 17.499 | 15.666 / 16.753 / 17.217 / 16.905 / 17.518 |
| low-body | 2.559 / 2.288 / 2.442 / 2.560 / 2.790 | 4.475 / 5.093 / 4.547 / 4.857 / 4.815 | 4.411 / 4.869 / 4.801 / 4.843 / 5.221 |
| app-signature | 3.106 / 3.796 / 4.070 / 4.143 / 4.122 | 1.437 / 1.354 / 1.398 / 1.468 / 1.497 | 1.400 / 1.411 / 1.274 / 1.387 / 1.430 |
| middle-signature | 11.749 / 11.824 / 14.949 / 13.639 / 13.784 | 8.895 / 9.454 / 9.213 / 9.930 / 10.262 | 9.013 / 8.904 / 9.121 / 10.075 / 9.704 |
| low-signature | 9.730 / 10.629 / 12.042 / 11.468 / 11.606 | 8.310 / 7.684 / 7.936 / 8.282 / 9.019 | 7.779 / 8.556 / 8.086 / 8.809 / 8.617 |
| compose | 5.396 / 5.291 / 6.776 / 6.224 / 5.826 | 11.062 / 11.352 / 11.377 / 12.109 / 12.563 | 11.584 / 2.560 / 2.700 / 2.963 / 3.107 |
| value | 1.619 / 1.804 / 1.810 / 1.805 / 1.775 | 0.430 / 0.451 / 0.437 / 0.437 / 0.473 | 0.432 / 0.424 / 0.430 / 0.468 / 0.444 |
| new-resource | 2.076 / 2.417 / 2.393 / 2.323 / 2.350 | 0.767 / 0.791 / 0.794 / 0.787 / 0.775 | 0.751 / 0.668 / 0.793 / 0.769 / 0.721 |
| manifest | 1.286 / 1.411 / 1.522 / 1.409 / 1.403 | 0.549 / 0.637 / 0.697 / 0.644 / 0.617 | 0.639 / 0.616 / 0.555 / 0.656 / 0.645 |
| test | 2.061 / 2.343 / 2.950 / 2.504 / 3.034 | 0.739 / 0.703 / 0.711 / 0.711 / 0.801 | 0.744 / 0.715 / 0.682 / 0.710 / 0.796 |

</details>
