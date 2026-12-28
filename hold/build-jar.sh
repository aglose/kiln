#!/bin/bash
# Rebuilds tandoor-walk.jar from src/tandoor/Walk.java. Needs a JDK (17 or newer).
cd "$(dirname "$0")"; t=$(mktemp -d); javac --release 17 -d "$t" src/tandoor/Walk.java && jar cf tandoor-walk.jar -C "$t" tandoor; rm -rf "$t"
