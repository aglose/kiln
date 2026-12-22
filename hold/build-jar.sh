#!/bin/bash
# Rebuilds kiln-walk.jar from src/kiln/Walk.java. Needs a JDK (17 or newer).
cd "$(dirname "$0")"; t=$(mktemp -d); javac --release 17 -d "$t" src/kiln/Walk.java && jar cf kiln-walk.jar -C "$t" kiln; rm -rf "$t"
