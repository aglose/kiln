#!/usr/bin/env bash
# Started by fetch.js. Runs the rest of its command line, and holds a lock until that is done: Tandoor waits for the lock, not for this process, so it cannot wait for something that has died.
exec 9> "$TANDOOR_FETCH" && flock 9 && : > "$TANDOOR_FETCH.started" || exit 1
"$@" > "$TANDOOR_FETCH.log" 2>&1 9>&-
