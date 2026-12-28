#!/usr/bin/env bash
# Publishes to crates.io, in the order they need each other, each crate whose version is not there.
# cargo waits for one to be listed before it goes on.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -z "${CARGO_REGISTRY_TOKEN:-}" ]; then
  echo "crates.sh: CARGO_REGISTRY_TOKEN is not set" >&2
  exit 1
fi

metadata="$(cargo metadata --locked --no-deps --format-version 1)"

if [[ "${GITHUB_REF_NAME:-}" == v* ]]; then
  tag_ver="${GITHUB_REF_NAME#v}"
  crate_ver="$(printf '%s' "$metadata" | node -e 'let s="";process.stdin.on("data",(d)=>s+=d).on("end",()=>{const p=JSON.parse(s).packages.find((x)=>x.name==="entomatica");if(!p||!p.version)process.exit(1);console.log(p.version);})')"
  if [ "$crate_ver" != "$tag_ver" ]; then
    echo "crates.sh: tag v$tag_ver does not match entomatica crate version $crate_ver" >&2
    exit 1
  fi
fi

# Legacy Long Horizon crates (`longhorizen-core`, `longhorizen-store`, `longhorizen-embed`)
# are deprecated in favor of the standalone Ento-zon v2 native add-on (`ento.zon`) and
# `entomatica measure`. Crates.io names cannot be renamed in place; keep publishing
# compatibility versions only while `vendor/longhorizen/` remains in this workspace, then
# drop them from this loop once the legacy adapter is removed.
for name in longhorizen-core longhorizen-store longhorizen-embed entomatica; do
  version="$(printf '%s' "$metadata" | node -e 'let s="";process.stdin.on("data",(d)=>s+=d).on("end",()=>{const p=JSON.parse(s).packages.find((x)=>x.name===process.argv[1]);if(!p||!p.version)process.exit(1);console.log(p.version);})' "$name")"
  if [ -z "$version" ]; then
    echo "crates.sh: could not resolve version for $name" >&2
    exit 1
  fi
  code="$(curl -sS --retry 3 --retry-delay 2 --connect-timeout 15 --max-time 30 -o /dev/null -w '%{http_code}' -A 'entomatica release workflow' "https://crates.io/api/v1/crates/$name/$version")"
  case "$code" in
    200)
      echo "$name $version is there"
      continue
      ;;
    404)
      cargo publish --locked -p "$name"
      ;;
    *)
      echo "crates.sh: unexpected HTTP $code probing crates.io for $name $version" >&2
      exit 1
      ;;
  esac
done
