#!/usr/bin/env bash
# Linux CI only. Give the test command the serial of a fresh headless emulator.
set -euo pipefail
: "${ANDROID_HOME:?}" "${RUNNER_TEMP:?}" "${SYSTEM_IMAGE:?}"
sudo chown "$USER" /dev/kvm
tools="$ANDROID_HOME/cmdline-tools/latest/bin"
"$tools/sdkmanager" "emulator" "platform-tools" "platforms;android-36" "build-tools;36.0.0" "$SYSTEM_IMAGE"
export PATH="$ANDROID_HOME/platform-tools:$PATH"
export ANDROID_AVD_HOME="$RUNNER_TEMP/avd"
mkdir -p "$ANDROID_AVD_HOME"
device=()
if [[ -n "${AVD_DEVICE:-}" ]]; then device=(--device "$AVD_DEVICE"); fi
echo no | "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" create avd "${device[@]}" \
  --name tandoor --package "$SYSTEM_IMAGE"
"$ANDROID_HOME/emulator/emulator" -list-avds | grep -Fx tandoor
serial=emulator-5554
log="$RUNNER_TEMP/emulator.log"
adb start-server
"$ANDROID_HOME/emulator/emulator" -avd tandoor -port 5554 -accel on -gpu swiftshader \
  -no-window -no-audio -no-boot-anim -no-snapshot > "$log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
ready=false
for _ in {1..150}; do
  if ! kill -0 "$pid" 2>/dev/null; then break; fi
  if [[ "$(adb -s "$serial" shell getprop sys.boot_completed 2>/dev/null)" == 1 ]]; then
    ready=true
    break
  fi
  sleep 2
done
if [[ "$ready" != true ]]; then
  echo "::error::Android emulator failed to boot"
  tail -100 "$log"
  exit 1
fi
"$@" --device "$serial"
