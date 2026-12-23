#!/usr/bin/env bash
# The work of action.yml. Reads KILN_* from the step; see the inputs there.
set -euo pipefail
note() { echo "kiln: $1"; [ -z "${GITHUB_ACTIONS:-}" ] || echo "::notice title=Kiln::$1"; }
store="$HOME/.cache/kiln-store-$KILN_KEY"; report="$RUNNER_TEMP/kiln-${KILN_JOB//[^A-Za-z0-9_.-]/_}.json"
KILN_HIDE_ENV="${KILN_HIDE_ENV//$'\n'/ }"; KILN_JOB="${KILN_JOB//$'\n'/ }"
if [ "$KILN_SAVES" = prepare ]; then KILN_SAVE=false; fi  # the cache step still saves what `kiln prepare` makes
if [ -z "$GRADLE_ENCRYPTION_KEY" ]; then
  unset GRADLE_ENCRYPTION_KEY
  note "no encryption-key, so Gradle's setup is not carried over. Forks and Dependabot get no secrets, and a reusable workflow has to be handed them."
fi
base=""
if [ "$KILN_PR" = true ] && { [ "$KILN_SKIP" = true ] || [ "$KILN_SHADOW" = true ]; }; then
  if [ "$KILN_BASE" = 'HEAD^1' ] && [ "$(git rev-parse HEAD)" != "$GITHUB_SHA" ]; then
    note "this checkout is not the pull request's merge commit, so everything runs. Remove 'ref' from the checkout step, or set 'base'."
  elif ! git rev-parse -q --verify "$KILN_BASE^{commit}" > /dev/null; then
    note "git does not know $KILN_BASE here, so everything runs. Give actions/checkout 'fetch-depth: 2'."
  else
    base="$KILN_BASE"
  fi
fi

if [ -z "$KILN_TASKS" ]; then  # only set up: later steps call kilnw
  live="$HOME/.cache/kiln-live"; rm -rf "$live"; mkdir -p "$live"
  if [ "${KILN_FETCHING:-}" != true ] && [ -d "$store" ]; then rmdir "$live"; mv "$store" "$live"; fi  # what is still on its way, kilnw moves
  if [ "$KILN_SHADOW" = true ] || [ "$KILN_SKIP" = true ]; then base=""; note "skip and shadow need 'tasks'; everything runs."; fi
  if [ "${KILN_FETCHING:-}" != true ] && [ -n "${KILN_FETCH:-}" ]; then echo "KILN_FETCH=" >> "$GITHUB_ENV"; fi  # an earlier step's
  echo "$GITHUB_ACTION_PATH" >> "$GITHUB_PATH"
  {
    echo "KILN_STORE=$live"; echo "KILN_PUBLISH=$store"; echo "KILN_JOB=$KILN_JOB"; echo "KILN_SAVE=$KILN_SAVE"; echo "KILN_BASE=$base"; echo "KILN_HIDE_ENV=$KILN_HIDE_ENV"; echo "KILN_WARM=$KILN_WARM"; echo "KILN_REPORT=$report"
    [ -z "${GRADLE_ENCRYPTION_KEY:-}" ] || echo "GRADLE_ENCRYPTION_KEY=$GRADLE_ENCRYPTION_KEY"
  } >> "$GITHUB_ENV"
  exit 0
fi

export KILN_STORE="$store" KILN_PUBLISH= KILN_FETCH=  # an earlier set-up step of this job may have set the second
opts=(--job "$KILN_JOB")
if [ "$KILN_SAVE" = true ]; then opts+=(--save); fi
if [ -n "$base" ]; then opts+=(--base "$base"); fi
if [ "$KILN_SHADOW" = true ]; then opts+=(--shadow); fi
rm -f "$report"; code=0
"$GITHUB_ACTION_PATH/kiln" run "${opts[@]}" --report "$report" --tasks "$KILN_TASKS" || code=$?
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
