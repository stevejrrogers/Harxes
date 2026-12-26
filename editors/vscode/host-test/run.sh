#!/bin/sh
# Tests the extension in a VS Code window of its own. CODE names the program,
# BUILD the kind of harxes-cli to use.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
code=${CODE:-code}
PATH="$here/../../../target/${BUILD:-debug}:$PATH"
export PATH
work=$(mktemp -d "${TMPDIR:-/tmp}/hxv.XXXX")
mkdir "$work/home" "$work/project"
node "$here/model.js" > "$work/port" &
model=$!
trap 'kill $model 2>/dev/null; rm -rf "$work"' EXIT
while [ ! -s "$work/port" ]; do sleep 0.1; done
echo one > "$work/project/a.txt"
cat > "$work/home/config.json" <<JSON
{"active_provider": "fake", "providers": {"fake": {"id": "fake", "default_model": "small",
 "base_url": "http://127.0.0.1:$(cat "$work/port")/v1/chat/completions", "api_key_env": "FAKE_KEY"}}}
JSON
export HARXES_HOME="$work/home" FAKE_KEY=key HARXES_TEST_LOG="$work/log"
: > "$work/log"
"$code" --wait --user-data-dir "$work/user" --extensions-dir "$work/extensions" --disable-workspace-trust \
  --skip-welcome --skip-release-notes --disable-telemetry --disable-updates \
  --extensionDevelopmentPath="$here/.." --extensionTestsPath="$here" "$work/project" > "$work/out" 2>&1 &
editor=$!
# The window sometimes stays open after the last test; it gets a while to close.
left=600
while kill -0 $editor 2>/dev/null && [ $left -gt 0 ]; do
  if grep -q '^done$' "$work/log" && [ $left -gt 20 ]; then left=20; fi
  left=$((left - 1))
  sleep 0.5
done
if kill -0 $editor 2>/dev/null; then
  echo "the window did not close by itself"
  pkill -f "$work/user" || true
fi
cat "$work/log"
grep -q '^done$' "$work/log" || { tail -30 "$work/out"; exit 1; }
