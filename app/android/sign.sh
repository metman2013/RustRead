#!/bin/sh
# Signs the APK that was just built: sign.sh OUTPUT.apk
#
# Android only updates an app signed with the same key as before. That key is a
# base64-encoded PKCS #12 file in ANDROID_SIGNING_KEY. Its password is no secret;
# the file as a whole is. Without it, for tests, a throwaway key is used.
set -e
output=$1
cd "$(dirname "$0")/.."
tools=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
key=$(mktemp -d)/key.p12
if [ -n "$ANDROID_SIGNING_KEY" ]; then
  printf %s "$ANDROID_SIGNING_KEY" | base64 -d > "$key"
else
  keytool -genkeypair -keystore "$key" -storetype PKCS12 -storepass rustread \
    -alias rustread -dname CN=Test -keyalg RSA -keysize 2048 -validity 30
fi
unsigned=$(find gen/android/app/build/outputs/apk -name '*-release-unsigned.apk')
"$tools/zipalign" -P 16 -f 4 "$unsigned" "$key.apk"
"$tools/apksigner" sign --ks "$key" --ks-pass pass:rustread --ks-key-alias rustread \
  --out "$output" "$key.apk"
"$tools/apksigner" verify --print-certs "$output"
rm -r "$(dirname "$key")"
