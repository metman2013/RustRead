#!/bin/sh
# Generates the Android project in gen/android and puts our own parts into it.
set -e
cd "$(dirname "$0")/.."
npm run tauri -- android init --ci
npm run tauri -- icon ../web/icon.svg
cp android/MainActivity.kt gen/android/app/src/main/java/io/github/metman2013/rustread/MainActivity.kt

# The app's own reader, and servers at home, are reached without HTTPS.
gradle=gen/android/app/build.gradle.kts
sed 's/\(usesCleartextTraffic"\] = \)"false"/\1"true"/' "$gradle" > "$gradle.new"
mv "$gradle.new" "$gradle"
if [ "$(grep -c 'usesCleartextTraffic"\] = "true"' "$gradle")" != 2 ]; then
  echo "could not allow plain HTTP in $gradle" >&2
  exit 1
fi
