# Compiler thread count in a warm KotlinConf session

[Run 53075387195](https://github.com/aglose/tandoor/actions/runs/53075387195)
used one release binary from 8f8e519 with
[the profiling script](https://github.com/aglose/tandoor/blob/91d78f2/engine/tests/warm_compiler.py).
It ran all 14 structural edits in six sessions on the same hosted Linux
machine. The default was three HotSpot JIT threads. With two, three or four
threads the virtual machine kept one C1 thread and varied the C2 count.
The order was default, two, four, four, two, default. Each session started
a new server with a copy of the same primed output tree and a fresh app body
edit to warm Kotlin. Action caching was off. Setup and test priming took
82.577 seconds.

[All observations](threads.csv) include setup, restarts, warm-up, unchanged
builds and the separate clean references. This table reports medians of two
sessions, except for maximum sampled RSS. Times are seconds. The total covers
the 14 edits only. C2 CPU comes from Linux task counters at request boundaries.
It can include concurrent compiler threads and miss threads that exited.
Class-load logging was on in every timed session.

| Measurement | Default | Two | Four |
|---|---:|---:|---:|
| Wall sum | 67.49 | 64.32 | 77.53 |
| C2 CPU sum | 116.88 | 58.36 | 174.50 |
| Peak RSS MiB | 2686 | 2492 | 2594 |
| First middle statements | 14.68 | 13.39 | 18.43 |
| Middle function | 6.53 | 7.03 | 7.57 |
| Annotated middle function | 6.22 | 6.59 | 5.98 |
| Low function | 1.39 | 1.60 | 1.49 |
| First Compose call | 10.49 | 8.98 | 12.75 |

The first low edit also loaded about 9,526 Kotlin classes after the app and
shared module had compiled. Thread counts did not remove this cost. The
[separate loader experiment](https://github.com/aglose/tandoor/actions/runs/53075342739)
tests a different change.

All six sessions agreed on the signed APK, exact ordered warnings, production
Kotlin and Java class files, module metadata, lookup bytes and executed step
names for each edit. Independent same-path offline builds checked all four
middle edits and the final Compose edit, including 1,039 output files and
2,022 warning records per clean reference.

Keep the existing thread count. The reduction in C2 CPU with two threads did
not translate to consistent elapsed savings. Both pairs slowed down for middle
functions and the low function. Four threads cost more elapsed time overall.
This screen has one host and no Gradle control. It cannot establish a gain
against tuned Gradle.
