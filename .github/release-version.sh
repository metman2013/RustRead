#!/bin/sh
# Prints the version, and whether this run of release.yml should publish it.
set -e
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
grep -qx "version = \"$version\"" app/Cargo.toml || { echo "::error::app/Cargo.toml has another version than Cargo.toml" >&2; exit 1; }
if [ "$GITHUB_REF_TYPE" = tag ]; then
  [ "$GITHUB_REF_NAME" = "v$version" ] || { echo "::error::Cargo.toml has version $version" >&2; exit 1; }
  publish=true
else
  # The tag may be there when a run is repeated, as the first attempt made it.
  tagged=$(git ls-remote origin "refs/tags/v$version")
  if [ -z "$tagged" ]; then publish=true
  elif [ "${GITHUB_RUN_ATTEMPT:-1}" -gt 1 ] && [ "${tagged%%[!0-9a-f]*}" = "$GITHUB_SHA" ]; then publish=true
  else publish=false
  fi
fi
echo "version=$version"
echo "publish=$publish"
