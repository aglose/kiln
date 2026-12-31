# Local editing on three Android apps

The [first screen](https://github.com/aglose/tandoor/actions/runs/52929251285)
used [the local race](../LOCAL-RACE.md) at `f1afb03`, main at `438a8a0` and
[the Metro candidate](https://github.com/aglose/tandoor/pull/122) at
`dab971e`. The candidate has changed since this run. Each app ran on one
hosted 4-CPU Ubuntu runner. These results identify where to investigate.
Repeat on a second runner before claiming a gain.

The three body cases and the Compose preview case change one string
literal each. These results do not measure adding statements, functions or
UI nodes. The [structural suite](../LOCAL-RACE.md#structural-edits)
measures those separately.

Each cell gives median wall seconds (minimum–maximum) for five sessions.
Gap is candidate time minus half the Gradle time in seconds. A positive
number is time still to save. Paired change is the median percentage
change from main to the candidate within each session. Expand the tables
for every observation. Rounds 1, 3 and 5 ran Gradle, main, candidate.
Rounds 2 and 4 reversed that order. All signed APK comparisons, clean
rebuilds and test checks passed. At this revision a stopping worker
could still be counted in the next tool's startup RSS. Later runs wait
for the worker to exit.

## Where time went

* On DuckDuckGo, main's largest gap was the middle signature change.
  It took 69.23 s against a 19.69 s target, with 60.63 s of Kotlin work.
  The candidate's largest gap was the app body. All five edits slowed
  down. Kotlin went from 21.93 to 70.44 s and KSP from 9.83 to 11.00 s.
  Undo and branch return went the other way. Their Kotlin times fell
  from 14.40 and 10.21 s to 0.61 and 0.63 s. A low module body edit
  still ran 63.88 s of KSP across parallel tasks.
* On HomeSafe, Kotlin accounted for 22.00 s on main and 22.61 s on the
  candidate for the middle body edit. Half the Gradle time was 13.12 s.
* On KotlinConf, the Compose edit spent 9.95 s in Kotlin on main and
  9.92 s on the candidate. The entire build needed to fit in 3.02 s.
  The first edit to this file in each session had no previous whole
  compilation in the server's in-memory history.

Step seconds are sums across modules. Concurrent steps can overlap and
the medians of separate steps need not add to median wall time.

## Measurements

### [DuckDuckGo playDebug](https://github.com/aglose/tandoor/actions/runs/52929251285) (4 CPUs)

Gradle used the project settings. Peak RSS was 11360 / 11205 / 8480 MiB in column order. The host had at least 3622 MiB available.

| Case | Gradle | Main | Candidate | Gap | Paired change |
|---|---:|---:|---:|---:|---:|
| app-body | 33.48 (32.35–39.83) | 35.64 (32.01–39.45) | 86.33 (70.87–88.97) | +69.59 | +129.2% |
| middle-signature | 39.38 (32.00–43.95) | 69.23 (67.45–70.54) | 61.29 (56.86–61.87) | +41.60 | -11.5% |
| low-body | 6.26 (6.05–7.19) | 21.75 (19.44–21.96) | 21.72 (21.12–23.13) | +18.59 | +0.7% |
| app-signature | 74.37 (50.20–79.26) | 29.15 (27.61–32.13) | 54.69 (51.37–55.28) | +17.50 | +89.4% |
| middle-body | 20.03 (18.06–29.65) | 27.27 (24.10–30.38) | 26.34 (25.88–30.09) | +16.32 | -1.9% |
| compose | 7.10 (6.75–7.35) | 12.27 (11.99–13.08) | 18.96 (18.50–19.10) | +15.41 | +53.0% |
| low-signature | 28.16 (25.40–29.88) | 27.85 (27.58–28.07) | 27.48 (27.33–28.25) | +13.39 | -0.9% |
| test | 2.08 (1.75–3.27) | 3.67 (3.04–3.84) | 3.44 (3.16–3.69) | +2.40 | -7.1% |
| branch | 5.52 (5.26–5.65) | 13.55 (13.27–13.77) | 3.96 (3.77–4.09) | +1.20 | -70.8% |
| manifest | 5.77 (5.61–6.30) | 3.28 (3.13–3.71) | 3.45 (3.11–3.74) | +0.56 | -4.6% |
| undo | 7.49 (7.03–7.62) | 17.59 (16.33–18.44) | 4.14 (4.07–4.28) | +0.40 | -76.2% |
| value | 8.56 (8.26–9.18) | 2.99 (2.90–3.19) | 3.12 (2.86–3.29) | -1.16 | +3.1% |
| unchanged | 4.49 (4.08–6.65) | 0.42 (0.39–0.45) | 0.46 (0.45–0.48) | -1.79 | +7.9% |
| new-resource | 18.09 (17.50–20.40) | 5.53 (5.38–6.37) | 5.65 (5.45–5.69) | -3.40 | +1.2% |
| restart | 19.79 (18.99–20.88) | 1.66 (1.41–3.06) | 1.24 (0.77–2.88) | -8.65 | -43.6% |

<details><summary>All five rounds by case in seconds</summary>

| Case | Gradle | Main | Candidate |
|---|---|---|---|
| restart | 19.611 / 18.986 / 20.148 / 20.876 / 19.787 | 3.063 / 1.412 / 1.656 / 1.524 / 2.527 | 1.542 / 0.796 / 1.245 / 0.769 / 2.877 |
| unchanged | 6.651 / 4.490 / 4.475 / 4.083 / 4.721 | 0.436 / 0.422 / 0.409 / 0.389 / 0.449 | 0.452 / 0.455 / 0.464 / 0.480 / 0.450 |
| app-body | 39.834 / 33.476 / 34.157 / 33.457 / 32.346 | 32.012 / 39.449 / 36.807 / 35.644 / 32.730 | 88.969 / 88.698 / 84.345 / 70.869 / 86.327 |
| undo | 7.505 / 7.487 / 7.624 / 7.032 / 7.415 | 17.593 / 17.982 / 16.334 / 17.468 / 18.438 | 4.144 / 4.283 / 4.073 / 4.184 / 4.111 |
| branch | 5.651 / 5.518 / 5.559 / 5.262 / 5.283 | 13.774 / 13.553 / 13.274 / 13.504 / 13.573 | 3.841 / 4.091 / 3.768 / 4.017 / 3.961 |
| middle-body | 29.650 / 20.474 / 20.032 / 18.387 / 18.055 | 27.807 / 27.267 / 26.582 / 30.381 / 24.102 | 27.270 / 25.881 / 30.091 / 26.335 / 25.878 |
| low-body | 7.189 / 6.356 / 6.059 / 6.054 / 6.264 | 21.747 / 21.768 / 19.633 / 21.957 / 19.443 | 21.384 / 21.931 / 21.116 / 21.722 / 23.128 |
| app-signature | 50.201 / 74.369 / 79.261 / 76.156 / 72.534 | 30.201 / 29.146 / 28.694 / 32.132 / 27.606 | 53.016 / 55.200 / 54.686 / 51.372 / 55.284 |
| middle-signature | 33.534 / 39.569 / 43.955 / 39.385 / 32.000 | 70.541 / 68.472 / 67.454 / 69.226 / 69.971 | 56.859 / 61.609 / 60.501 / 61.294 / 61.869 |
| low-signature | 27.780 / 29.880 / 28.169 / 28.162 / 25.402 | 28.068 / 27.724 / 27.582 / 27.846 / 27.901 | 27.462 / 27.708 / 27.331 / 28.252 / 27.476 |
| compose | 6.749 / 7.213 / 7.347 / 7.096 / 6.784 | 13.014 / 12.271 / 13.081 / 12.112 / 11.994 | 18.503 / 18.774 / 19.104 / 18.963 / 19.028 |
| value | 8.264 / 9.117 / 9.176 / 8.559 / 8.312 | 3.045 / 2.896 / 3.192 / 2.914 / 2.994 | 2.861 / 3.206 / 3.290 / 2.927 / 3.124 |
| new-resource | 17.499 / 19.268 / 18.086 / 18.014 / 20.400 | 5.533 / 5.382 / 5.416 / 5.551 / 6.365 | 5.454 / 5.688 / 5.648 / 5.619 / 5.678 |
| manifest | 5.767 / 6.304 / 5.607 / 5.995 / 5.766 | 3.279 / 3.131 / 3.158 / 3.711 / 3.336 | 3.110 / 3.448 / 3.741 / 3.540 / 3.164 |
| test | 2.108 / 2.077 / 1.745 / 1.905 / 3.269 | 3.841 / 3.668 / 3.704 / 3.246 / 3.041 | 3.330 / 3.156 / 3.442 / 3.515 / 3.692 |

</details>

### [KotlinConf](https://github.com/aglose/tandoor/actions/runs/52929251285) (4 CPUs)

Gradle used the project settings. Peak RSS was 3827 / 3668 / 2442 MiB in column order. The host had at least 11196 MiB available.

| Case | Gradle | Main | Candidate | Gap | Paired change |
|---|---:|---:|---:|---:|---:|
| compose | 6.04 (5.89–6.18) | 10.85 (10.70–10.95) | 10.85 (10.72–10.98) | +7.83 | +0.4% |
| middle-body | 19.45 (19.16–19.74) | 15.55 (15.37–15.75) | 14.85 (14.59–15.18) | +5.13 | -4.6% |
| low-body | 2.27 (2.15–2.36) | 4.78 (4.75–4.98) | 4.88 (4.81–4.90) | +3.74 | +1.6% |
| low-signature | 10.39 (10.01–10.66) | 7.90 (7.71–8.59) | 7.90 (7.57–8.14) | +2.71 | -4.2% |
| middle-signature | 12.73 (12.52–13.41) | 9.40 (8.84–10.06) | 9.02 (8.65–9.48) | +2.65 | -5.8% |
| app-body | 3.00 (2.88–3.08) | 1.35 (1.30–1.36) | 1.69 (1.63–1.74) | +0.19 | +25.5% |
| manifest | 1.42 (1.36–1.45) | 0.71 (0.71–0.75) | 0.73 (0.72–0.79) | +0.02 | +1.8% |
| new-resource | 2.11 (1.98–2.14) | 0.83 (0.79–0.91) | 0.82 (0.80–0.86) | -0.23 | +0.5% |
| branch | 1.11 (1.08–1.16) | 0.30 (0.29–0.35) | 0.30 (0.29–0.36) | -0.26 | -4.5% |
| undo | 1.18 (1.15–1.19) | 0.31 (0.30–0.36) | 0.32 (0.29–0.36) | -0.27 | -2.2% |
| value | 1.82 (1.73–1.96) | 0.48 (0.48–0.49) | 0.49 (0.48–0.50) | -0.42 | +1.7% |
| test | 2.35 (2.22–2.46) | 0.79 (0.75–0.84) | 0.74 (0.72–0.79) | -0.43 | -6.0% |
| unchanged | 1.00 (0.98–1.01) | 0.03 (0.03–0.04) | 0.03 (0.03–0.04) | -0.47 | +1.5% |
| app-signature | 3.56 (3.33–3.69) | 1.46 (1.41–1.51) | 1.22 (1.08–1.34) | -0.56 | -18.3% |
| restart | 7.62 (7.51–7.69) | 0.07 (0.07–0.08) | 0.09 (0.08–0.10) | -3.72 | +27.6% |

<details><summary>All five rounds by case in seconds</summary>

| Case | Gradle | Main | Candidate |
|---|---|---|---|
| restart | 7.588 / 7.694 / 7.637 / 7.509 / 7.621 | 0.073 / 0.077 / 0.066 / 0.080 / 0.069 | 0.093 / 0.083 / 0.092 / 0.079 / 0.096 |
| unchanged | 1.011 / 1.009 / 0.977 / 1.000 / 0.981 | 0.033 / 0.034 / 0.034 / 0.036 / 0.034 | 0.035 / 0.035 / 0.035 / 0.036 / 0.034 |
| app-body | 3.030 / 2.997 / 2.884 / 3.076 / 2.918 | 1.304 / 1.346 / 1.299 / 1.356 / 1.346 | 1.704 / 1.739 / 1.631 / 1.678 / 1.689 |
| undo | 1.186 / 1.155 / 1.180 / 1.173 / 1.181 | 0.359 / 0.307 / 0.302 / 0.299 / 0.329 | 0.316 / 0.290 / 0.359 / 0.292 / 0.355 |
| branch | 1.106 / 1.079 / 1.159 / 1.099 / 1.114 | 0.348 / 0.289 / 0.293 / 0.300 / 0.352 | 0.289 / 0.336 / 0.363 / 0.287 / 0.295 |
| middle-body | 19.159 / 19.449 / 19.655 / 19.738 / 19.437 | 15.753 / 15.559 / 15.503 / 15.547 / 15.373 | 15.028 / 15.183 / 14.761 / 14.588 / 14.852 |
| low-body | 2.148 / 2.283 / 2.361 / 2.251 / 2.271 | 4.979 / 4.748 / 4.781 / 4.768 / 4.965 | 4.878 / 4.896 / 4.894 / 4.846 / 4.810 |
| app-signature | 3.330 / 3.580 / 3.517 / 3.687 / 3.556 | 1.459 / 1.515 / 1.494 / 1.415 / 1.431 | 1.078 / 1.337 / 1.221 / 1.110 / 1.324 |
| middle-signature | 13.120 / 13.409 / 12.726 / 12.518 / 12.532 | 8.839 / 9.398 / 10.063 / 9.217 / 9.427 | 9.245 / 8.653 / 9.478 / 9.017 / 8.834 |
| low-signature | 10.394 / 10.590 / 10.011 / 10.657 / 10.318 | 7.904 / 7.871 / 8.299 / 7.709 / 8.591 | 7.570 / 7.995 / 7.904 / 8.137 / 7.800 |
| compose | 6.178 / 5.886 / 6.008 / 6.080 / 6.036 | 10.855 / 10.782 / 10.704 / 10.936 / 10.950 | 10.966 / 10.852 / 10.722 / 10.980 / 10.762 |
| value | 1.726 / 1.825 / 1.798 / 1.951 / 1.957 | 0.485 / 0.482 / 0.482 / 0.481 / 0.480 | 0.500 / 0.499 / 0.490 / 0.481 / 0.486 |
| new-resource | 2.099 / 2.134 / 1.979 / 2.107 / 2.139 | 0.789 / 0.829 / 0.888 / 0.905 / 0.801 | 0.863 / 0.846 / 0.822 / 0.808 / 0.804 |
| manifest | 1.424 / 1.401 / 1.419 / 1.450 / 1.360 | 0.715 / 0.713 / 0.706 / 0.747 / 0.710 | 0.788 / 0.733 / 0.718 / 0.732 / 0.717 |
| test | 2.464 / 2.221 / 2.350 / 2.383 / 2.338 | 0.779 / 0.753 / 0.791 / 0.803 / 0.842 | 0.757 / 0.717 / 0.743 / 0.716 / 0.789 |

</details>

### [HomeSafe](https://github.com/aglose/tandoor/actions/runs/52929251285) (4 CPUs)

Gradle used the 6 GiB heap. Peak RSS was 4469 / 3891 / 2913 MiB in column order. The host had at least 10804 MiB available.

| Case | Gradle | Main | Candidate | Gap | Paired change |
|---|---:|---:|---:|---:|---:|
| middle-body | 26.23 (26.12–28.54) | 23.42 (22.37–24.11) | 23.93 (22.30–24.41) | +10.81 | -0.3% |
| low-body | 9.28 (8.99–10.02) | 10.49 (9.82–10.62) | 10.47 (9.77–10.64) | +5.83 | +0.1% |
| low-signature | 18.99 (18.23–20.67) | 12.96 (12.26–14.54) | 13.72 (12.64–14.05) | +4.23 | +2.6% |
| middle-signature | 17.30 (16.44–18.02) | 10.86 (9.98–11.87) | 11.23 (10.74–11.69) | +2.58 | +4.4% |
| test | 3.64 (3.58–3.79) | 3.20 (3.00–3.22) | 3.34 (3.11–3.40) | +1.51 | +4.6% |
| compose | 12.99 (12.03–13.13) | 7.69 (6.99–7.77) | 7.73 (7.00–8.18) | +1.23 | +3.5% |
| undo | 1.57 (1.55–1.62) | 1.43 (1.43–1.44) | 1.42 (1.42–1.47) | +0.64 | -0.9% |
| branch | 1.55 (1.48–1.64) | 1.35 (1.13–1.41) | 1.35 (1.22–1.44) | +0.58 | +1.9% |
| manifest | 1.81 (1.73–1.85) | 1.33 (1.22–1.48) | 1.45 (1.43–1.51) | +0.54 | +8.2% |
| app-body | 2.57 (2.54–2.69) | 1.55 (1.47–1.83) | 1.49 (1.45–1.53) | +0.21 | -3.2% |
| value | 2.42 (2.35–2.64) | 1.12 (0.97–1.13) | 1.07 (0.93–1.16) | -0.13 | -4.5% |
| new-resource | 2.95 (2.86–3.02) | 1.24 (1.23–1.43) | 1.28 (1.25–1.46) | -0.20 | +2.8% |
| app-signature | 3.60 (3.50–3.73) | 1.62 (1.49–1.75) | 1.51 (1.41–2.08) | -0.29 | -6.7% |
| unchanged | 1.28 (1.26–1.36) | 0.08 (0.08–0.08) | 0.08 (0.07–0.08) | -0.56 | -2.4% |
| restart | 8.86 (8.71–9.12) | 0.22 (0.20–0.23) | 0.20 (0.19–0.20) | -4.23 | -11.0% |

<details><summary>All five rounds by case in seconds</summary>

| Case | Gradle | Main | Candidate |
|---|---|---|---|
| restart | 9.116 / 8.856 / 8.705 / 8.789 / 8.911 | 0.232 / 0.203 / 0.233 / 0.203 / 0.222 | 0.201 / 0.197 / 0.194 / 0.189 / 0.198 |
| unchanged | 1.351 / 1.277 / 1.284 / 1.257 / 1.357 | 0.077 / 0.078 / 0.076 / 0.078 / 0.081 | 0.077 / 0.078 / 0.075 / 0.075 / 0.078 |
| app-body | 2.686 / 2.565 / 2.539 / 2.631 / 2.569 | 1.562 / 1.550 / 1.832 / 1.541 / 1.465 | 1.513 / 1.491 / 1.450 / 1.527 / 1.459 |
| undo | 1.596 / 1.570 / 1.621 / 1.546 / 1.573 | 1.444 / 1.435 / 1.431 / 1.444 / 1.435 | 1.423 / 1.422 / 1.472 / 1.417 / 1.443 |
| branch | 1.591 / 1.479 / 1.527 / 1.547 / 1.643 | 1.357 / 1.177 / 1.126 / 1.350 / 1.410 | 1.351 / 1.370 / 1.218 / 1.330 / 1.437 |
| middle-body | 28.537 / 26.230 / 26.117 / 26.229 / 27.717 | 24.113 / 23.416 / 23.040 / 22.370 / 23.747 | 23.928 / 24.041 / 22.565 / 22.301 / 24.410 |
| low-body | 10.021 / 8.991 / 9.538 / 9.276 / 9.041 | 10.487 / 10.512 / 9.816 / 9.846 / 10.622 | 10.466 / 10.520 / 10.054 / 9.769 / 10.636 |
| app-signature | 3.729 / 3.596 / 3.500 / 3.545 / 3.638 | 1.750 / 1.626 / 1.618 / 1.616 / 1.495 | 2.080 / 1.496 / 1.509 / 1.410 / 1.770 |
| middle-signature | 18.021 / 17.608 / 16.444 / 17.245 / 17.300 | 11.090 / 9.976 / 10.287 / 10.858 / 11.874 | 11.650 / 11.688 / 10.743 / 10.793 / 11.232 |
| low-signature | 20.668 / 18.715 / 18.989 / 18.230 / 19.247 | 13.533 / 14.540 / 12.263 / 12.607 / 12.955 | 13.721 / 13.906 / 12.641 / 12.931 / 14.047 |
| compose | 13.134 / 12.361 / 12.992 / 12.032 / 12.994 | 7.766 / 7.688 / 7.738 / 6.989 / 7.504 | 7.727 / 7.001 / 8.011 / 7.556 / 8.184 |
| value | 2.640 / 2.416 / 2.355 / 2.415 / 2.549 | 0.971 / 1.124 / 1.128 / 1.131 / 1.040 | 0.927 / 1.073 / 1.158 / 1.072 / 1.141 |
| new-resource | 3.018 / 2.862 / 3.017 / 2.909 / 2.948 | 1.242 / 1.243 / 1.431 / 1.229 / 1.282 | 1.276 / 1.398 / 1.251 / 1.462 / 1.260 |
| manifest | 1.824 / 1.735 / 1.847 / 1.793 / 1.812 | 1.333 / 1.220 / 1.448 / 1.231 / 1.483 | 1.442 / 1.452 / 1.433 / 1.446 / 1.511 |
| test | 3.784 / 3.592 / 3.581 / 3.644 / 3.788 | 3.005 / 3.201 / 3.217 / 3.213 / 3.200 | 3.336 / 3.250 / 3.405 / 3.113 / 3.348 |

</details>

## Server settings screened and rejected

Two separate 4-CPU screens kept the same fixtures, five rounds and
parity checks. The linked summaries include all pairs and peak memory.

* [Reducing hot method inlining](https://github.com/aglose/tandoor/actions/runs/52934939360)
  with `-XX:FreqInlineSize=40` on Linux servers (`3d2497c` against
  `438a8a0`) moved KotlinConf Compose from 14.00 to 14.31 s and the
  middle body edit from 20.97 to 20.73 s. Neither saved 2%.
* [Stopping at C1](https://github.com/aglose/tandoor/actions/runs/52941192892)
  on the server (`921321e` against `c2f447a`) moved HomeSafe's middle
  body from 22.82 to 23.93 s and low body from 10.01 to 10.53 s.
  Compose went from 8.14 to 7.79 s. This comparison also includes
  a vital lint change on main. It gave no reason to switch the server
  away from tiered compilation.
