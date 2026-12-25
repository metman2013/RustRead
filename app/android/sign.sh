#!/bin/sh
# Signs the APK that was just built: sign.sh OUTPUT.apk
#
# Android only updates an app signed with the same key as before. That key is a
# base64-encoded keystore with one key in ANDROID_KEYSTORE_BASE64, and its password
# is in ANDROID_KEYSTORE_PASSWORD. Without them, for tests, a throwaway key is used.
set -e
output=$1
cd "$(dirname "$0")/.."
tools=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
folder=$(mktemp -d)
trap 'rm -r "$folder"' EXIT
key=$folder/key
if [ -n "$ANDROID_KEYSTORE_BASE64" ]; then
  printf %s "$ANDROID_KEYSTORE_BASE64" | base64 -di > "$key"
else
  export ANDROID_KEYSTORE_PASSWORD=throwaway
  keytool -genkeypair -keystore "$key" -storepass throwaway -alias test \
    -dname CN=Test -keyalg RSA -keysize 2048 -validity 30
fi
unsigned=$(find gen/android/app/build/outputs/apk -name '*-release-unsigned.apk')
"$tools/zipalign" -P 16 -f 4 "$unsigned" "$key.apk"
"$tools/apksigner" sign --ks "$key" --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
  --out "$output" "$key.apk"
"$tools/apksigner" verify --print-certs "$output"
