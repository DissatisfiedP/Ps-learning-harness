#!/usr/bin/env bash
# Adds the permissions dictation needs (docs/dictation.md) to the manifest
# `cargo tauri android init` generates: the microphone, and the audio-mode
# change WebView makes when a page records. Tauri's config has no field for
# app permissions and the generated project is not checked in, so the
# manifest is the one place left. Run after every `cargo tauri android init`;
# running it twice changes nothing.
set -euo pipefail

manifest="$(dirname "$0")/../crates/app/gen/android/app/src/main/AndroidManifest.xml"
if [ ! -f "$manifest" ]; then
  echo "no $manifest: run \`cargo tauri android init\` first" >&2
  exit 1
fi

for permission in RECORD_AUDIO MODIFY_AUDIO_SETTINGS; do
  if ! grep -q "android.permission.$permission\"" "$manifest"; then
    grep -q '<application' "$manifest" || { echo "no <application> in $manifest" >&2; exit 1; }
    awk -v line="    <uses-permission android:name=\"android.permission.$permission\" />" '
      !done && /<application/ { print line; done = 1 }
      { print }
    ' "$manifest" > "$manifest.tmp"
    mv "$manifest.tmp" "$manifest"
  fi
done
