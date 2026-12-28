#!/usr/bin/env bash
# The work of action.yml. Reads TANDOOR_* from the step; see the inputs there.
set -euo pipefail
note() { echo "tandoor: $1"; [ -z "${GITHUB_ACTIONS:-}" ] || echo "::notice title=Tandoor::$1"; }
store="$HOME/.cache/tandoor-store-$TANDOOR_KEY"; report="$RUNNER_TEMP/tandoor-${TANDOOR_JOB//[^A-Za-z0-9_.-]/_}.json"
TANDOOR_HIDE_ENV="${TANDOOR_HIDE_ENV//$'\n'/ }"; TANDOOR_JOB="${TANDOOR_JOB//$'\n'/ }"
if [ "$TANDOOR_SAVES" = prepare ]; then TANDOOR_SAVE=false; fi  # the cache step still saves what `tandoor prepare` makes
if [ -z "$GRADLE_ENCRYPTION_KEY" ]; then
  unset GRADLE_ENCRYPTION_KEY
  note "no encryption-key, so Gradle's setup is not carried over. Forks and Dependabot get no secrets, and a reusable workflow has to be handed them."
fi
base=""
if [ "$TANDOOR_PR" = true ] && { [ "$TANDOOR_SKIP" = true ] || [ "$TANDOOR_SHADOW" = true ]; }; then
  if [ "$TANDOOR_BASE" = 'HEAD^1' ] && [ "$(git rev-parse HEAD)" != "$GITHUB_SHA" ]; then
    note "this checkout is not the pull request's merge commit, so everything runs. Remove 'ref' from the checkout step, or set 'base'."
  elif ! git rev-parse -q --verify "$TANDOOR_BASE^{commit}" > /dev/null; then
    note "git does not know $TANDOOR_BASE here, so everything runs. Give actions/checkout 'fetch-depth: 2'."
  else
    base="$TANDOOR_BASE"
  fi
fi

if [ -z "$TANDOOR_TASKS" ]; then  # only set up: later steps call tandoorw
  live="$HOME/.cache/tandoor-live"; rm -rf "$live"; mkdir -p "$live"
  if [ "${TANDOOR_FETCHING:-}" != true ] && [ -d "$store" ]; then rmdir "$live"; mv "$store" "$live"; fi  # what is still on its way, tandoorw moves
  if [ "$TANDOOR_SHADOW" = true ] || [ "$TANDOOR_SKIP" = true ]; then base=""; note "skip and shadow need 'tasks'; everything runs."; fi
  if [ "${TANDOOR_FETCHING:-}" != true ] && [ -n "${TANDOOR_FETCH:-}" ]; then echo "TANDOOR_FETCH=" >> "$GITHUB_ENV"; fi  # an earlier step's
  echo "$GITHUB_ACTION_PATH" >> "$GITHUB_PATH"
  {
    echo "TANDOOR_STORE=$live"; echo "TANDOOR_PUBLISH=$store"; echo "TANDOOR_JOB=$TANDOOR_JOB"; echo "TANDOOR_SAVE=$TANDOOR_SAVE"; echo "TANDOOR_BASE=$base"; echo "TANDOOR_HIDE_ENV=$TANDOOR_HIDE_ENV"; echo "TANDOOR_WARM=$TANDOOR_WARM"; echo "TANDOOR_REPORT=$report"
    [ -z "${GRADLE_ENCRYPTION_KEY:-}" ] || echo "GRADLE_ENCRYPTION_KEY=$GRADLE_ENCRYPTION_KEY"
  } >> "$GITHUB_ENV"
  exit 0
fi

export TANDOOR_STORE="$store" TANDOOR_PUBLISH= TANDOOR_FETCH=  # an earlier set-up step of this job may have set the second
opts=(--job "$TANDOOR_JOB")
if [ "$TANDOOR_SAVE" = true ]; then opts+=(--save); fi
if [ -n "$base" ]; then opts+=(--base "$base"); fi
if [ "$TANDOOR_SHADOW" = true ]; then opts+=(--shadow); fi
rm -f "$report"; code=0
"$GITHUB_ACTION_PATH/tandoor" run "${opts[@]}" --report "$report" --tasks "$TANDOOR_TASKS" || code=$?
if [ -f "$report" ]; then
  python3 - "$report" >> "$GITHUB_OUTPUT" <<'PY'
import json, sys
r = json.load(open(sys.argv[1]))
print("affected=" + ("true" if r["affected"] else "false")); print("skipped=" + json.dumps(r["skipped"])); print("reused=" + ("true" if r.get("reused") else "false"))
if "save_note" in r and r["save_note"] is None:
    print("saved=true")
PY
fi
exit $code
