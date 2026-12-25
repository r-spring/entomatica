#!/usr/bin/env bash
# Publishes to crates.io, in the order they need each other, each crate whose version is not there.
# cargo waits for one to be listed before it goes on. try-crate in release.yml compiled them all.
set -euo pipefail
cd "$(dirname "$0")/.."
for name in longhorizen-core longhorizen-store longhorizen-embed entomatica; do
  version="$(cargo metadata --locked --no-deps --format-version 1 | node -e 'let s="";process.stdin.on("data",(d)=>s+=d).on("end",()=>console.log(JSON.parse(s).packages.find((p)=>p.name===process.argv[1]).version))' "$name")"
  code="$(curl -s -o /dev/null -w '%{http_code}' -A 'entomatica release workflow' "https://crates.io/api/v1/crates/$name/$version")"
  if [ "$code" = 200 ]; then echo "$name $version is there"; continue; fi
  cargo publish --locked --no-verify -p "$name"
done
