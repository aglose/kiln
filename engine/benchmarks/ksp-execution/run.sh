#!/bin/bash
# Run this JVM-only counterexample against jars already in the Tandoor store.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for version in 2.3.12 2.3.16; do
  dir="$work/$version"
  mkdir -p "$dir/java"
  cp "$here"/Api.kt "$here"/Use.kt "$dir"
  path=""
  for dep in "symbol-processing-api-$version" "symbol-processing-common-deps-$version" "symbol-processing-aa-embeddable-$version" kotlin-stdlib-2.5.0 kotlinx-coroutines-core-jvm-1.8.0; do
    set -- "${TANDOOR_STORE:-$HOME/.cache/tandoor}"/files/*/"$dep.jar"
    test "$#" -eq 1 && test -f "$1" || { echo "Expected exactly one $dep.jar"; exit 2; }
    path="$path:$1"
    if [[ "$dep" == kotlin-stdlib-* ]]; then std="$1"; fi
  done
  echo "Testing KSP $version"
  javac -J-XX:ActiveProcessorCount=1 --release 17 -proc:none -cp "${path#:}" -d "$dir" "$here/Resolution.java"
  java -Didea.home.path="$dir" -XX:ActiveProcessorCount=1 -XX:TieredStopAtLevel=1 -Xmx512m -cp "$dir$path" Resolution "$dir" "$std"
  shasum -a 256 "$dir"/out-*/resources/symbols.txt
done
