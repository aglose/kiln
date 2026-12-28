#!/bin/sh
# Tests the worker's Android steps on small classes and manifests made here.
# usage: test/android.sh JARS ANDROID_JAR WORKER_CLASSPATH
#   JARS              any folder that has the files of android-jars.txt somewhere below it, for example ~/.gradle/caches/modules-2/files-2.1
#   ANDROID_JAR       $ANDROID_HOME/platforms/android-NN/android.jar
#   WORKER_CLASSPATH  Kotlin 2.4 build tools API jar
set -eu
[ $# = 3 ] || { sed -n 2,7p "$0"; exit 2; }
here=$(cd "$(dirname "$0")/.." && pwd); out=$(mktemp -d); trap 'rm -rf "$out"' EXIT
android=$2; api=$3; cp=$3; while read -r j; do f=$(find "$1" -name "$j" | head -1); [ -n "$f" ] || { echo "missing below $1: $j" >&2; exit 1; }; echo "$f" >> "$out/jars"; cp=$cp:$f; done < "$here/test/android-jars.txt"
# Select one Kotlin API adapter. Optional tools loaded by name (KSP,
# data binding, profiles) have their own classpaths and are not exercised here.
mkdir "$out/classes"
set -- "$here/test/tandoor/AndroidTest.java"
for unit in Worker Tools Kotlin Calls24 ClassFiles Names Javac Transform AsmChange Hierarchy Hilt HiltVisitor PerfVisitor Dex D8Tool Shrink Manifest; do
    set -- "$@" "$here/src/tandoor/$unit.java"
done
javac --release 21 -nowarn -d "$out/classes" -cp "$cp" "$@"
java -Xmx1g -cp "$out/classes:$api" tandoor.AndroidTest "$out/jars" "$android" "$out/work"
