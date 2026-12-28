#!/usr/bin/env bash
# First step of action.yml: names the folder of the saved setup, and clears it.
set -euo pipefail
if [ -n "$TANDOOR_TASKS" ]; then tasks="$(printf %s "$TANDOOR_TASKS" | git hash-object --stdin | cut -c1-12)"; else tasks=any; fi
store="$HOME/.cache/tandoor-store-$tasks"  # one folder per kind of step
if [ "$tasks" = any ] && [ -s "${TANDOOR_FETCH:-}.pid" ] && ! flock -n "$TANDOOR_FETCH" true; then  # an earlier step's fetch still writes there. This step takes its place
  kill -KILL -- "-$(cat "$TANDOOR_FETCH.pid")" 2> /dev/null || true
  flock -w 5 "$TANDOOR_FETCH" true || true
fi
for _ in 1 2 3; do rm -rf "$store" 2> /dev/null && break; sleep 0.2; done  # nothing left from another step of this job
{ echo "tasks=$tasks"; echo "save=$TANDOOR_SAVE"; echo "tandoorw=$GITHUB_ACTION_PATH/tandoorw"; } >> "$GITHUB_OUTPUT"
