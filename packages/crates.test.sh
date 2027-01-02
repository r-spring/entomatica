#!/usr/bin/env bash
# Offline exercise of the exact entry points used by Release. No credentials needed.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/crates.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
mkdir -p clients/vscode target/package
echo '{"version":"1.2.3"}' > clients/vscode/package.json
export GITHUB_OUTPUT="$tmp/output" RELEASE_TAG=v1.2.3
unset CARGO_REGISTRY_TOKEN VERIFIED_SHA256
archive=target/package/entomatica-1.2.3.crate
digest="$(printf 'archive' | sha256sum | cut -d' ' -f1)"

# Export bash functions so the tests also work with a noexec temporary directory.
cargo() {
  case "$1" in
    metadata) echo '{"packages":[{"name":"entomatica","version":"1.2.3"}],"target_directory":"target"}' ;;
    package)
      echo "$*" >> builds
      printf 'archive' > target/package/entomatica-1.2.3.crate
      ;;
    publish)
      [[ "$CARGO_REGISTRY_TOKEN" == fixture ]]
      echo "$*" >> uploads
      return "${UPLOAD_STATUS:-0}"
      ;;
    *) return 1 ;;
  esac
}
curl() {
  while [[ "$1" != -o ]]; do shift; done
  [[ "${!#}" == https://crates.io/api/v1/crates/entomatica/1.2.3 ]] || return 1
  cp registry "$2"
  echo "${HTTP:-200}"
  return "${NETWORK_STATUS:-0}"
}
export -f cargo curl
reject() {
  if bash "$script" "$1" > log 2>&1; then
    echo "Unexpected success for $1 ($2)" >&2
    exit 1
  fi
  grep -Fq "$2" log || { cat log >&2; exit 1; }
}

echo "{\"version\":{\"crate\":\"entomatica\",\"num\":\"1.2.3\",\"yanked\":false,\"checksum\":\"$digest\"}}" > registry
RELEASE_TAG=v1.2.4 reject check 'expected the GitHub release'
HTTP=403 reject check 'HTTP 403'
HTTP=404 NETWORK_STATUS=28 reject check 'could not check'
sed -i 's/false/true/' registry
reject check 'invalid or yanked'
sed -i 's/true/false/' registry
VERIFIED_SHA256=wrong reject check 'differs from the pre-release build'
bash "$script" check
[[ "$(cat output)" == publish=false && ! -e builds && ! -e uploads ]]

bash "$script" pack
grep -Fxq "sha256=$digest" output
HTTP=404 bash "$script" check
grep -Fxq 'publish=true' output
[[ "$(grep -c '^package --locked --registry crates-io -p entomatica$' builds)" == 2 ]]
HTTP=404 VERIFIED_SHA256=wrong reject check 'differs from the pre-release build'
export VERIFIED_SHA256="$digest"
HTTP=404 bash "$script" check
grep -Fxq 'package --locked --registry crates-io -p entomatica --no-verify' builds
reject publish 'missing crates.io token'
export CARGO_REGISTRY_TOKEN=fixture
echo 'changed' > "$archive"
reject publish 'archive changed'
[[ ! -e uploads ]]
printf 'archive' > "$archive"
bash "$script" publish
[[ "$(cat uploads)" == 'publish --locked --registry crates-io -p entomatica --no-verify' ]]
sed -i "s/$digest/$(printf '%064d' 0)/" registry
reject publish 'registry checksum differs'
if UPLOAD_STATUS=1 bash "$script" publish; then exit 1; fi
[[ "$(wc -l < uploads)" == 3 ]] # one call per attempt, even on failure
echo 'Crate release tests passed'
