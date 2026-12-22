#!/bin/sh
# Generates the Android project in gen/android and puts our own parts into it.
set -e
cd "$(dirname "$0")/.."
npm run tauri -- android init --ci
npm run tauri -- icon ../web/icon.svg
cp android/MainActivity.kt gen/android/app/src/main/java/io/github/metman2013/rustread/MainActivity.kt
