#!/bin/sh
# Tests the worker's Android steps on small classes and manifests made here.
# usage: test/android.sh JARS ANDROID_JAR WORKER_CLASSPATH
#   JARS              any folder that has the files of android-jars.txt somewhere below it, for example ~/.gradle/caches/modules-2/files-2.1
#   ANDROID_JAR       $ANDROID_HOME/platforms/android-NN/android.jar
#   WORKER_CLASSPATH  jars the other steps are compiled against (Kotlin's build tools API and KSP's API)
set -eu
[ $# = 3 ] || { sed -n 2,7p "$0"; exit 2; }
here=$(cd "$(dirname "$0")/.." && pwd); out=$(mktemp -d); trap 'rm -rf "$out"' EXIT
cp=$3; while read -r j; do f=$(find "$1" -name "$j" | head -1); [ -n "$f" ] || { echo "missing below $1: $j" >&2; exit 1; }; echo "$f" >> "$out/jars"; cp=$cp:$f; done < "$here/test/android-jars.txt"
mkdir "$out/classes"; javac --release 21 -nowarn -d "$out/classes" -cp "$cp" "$here"/src/kiln/*.java "$here"/test/kiln/AndroidTest.java
java -Xmx1g -cp "$out/classes:$3" kiln.AndroidTest "$out/jars" "$2" "$out/work"
