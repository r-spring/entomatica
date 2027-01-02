#!/usr/bin/env bash
# Run at the release checkout root. Only the final step receives the OIDC token.
set -euo pipefail

die() { echo "crates.sh: $*" >&2; exit 1; }
output() { echo "$1=$2" >> "${GITHUB_OUTPUT:-/dev/stdout}"; }
metadata="$(cargo metadata --locked --no-deps --format-version 1)"
version="$(jq -er '.packages[] | select(.name == "entomatica") | .version' <<< "$metadata")"
client="$(jq -er .version clients/vscode/package.json)"
[[ "$version" == "$client" ]] || die "entomatica $version differs from the editor version $client"
archive="$(jq -er .target_directory <<< "$metadata")/package/entomatica-$version.crate"
package=(--locked --registry crates-io -p entomatica)

# Only a matching, non-yanked entry counts. A network or registry error must
# never be interpreted as an invitation to upload.
registry_checksum() {
  local code
  code="$(curl --silent --show-error --retry 3 --connect-timeout 15 --max-time 30 \
    --user-agent 'entomatica release (github.com/r-spring/entomatica)' \
    -o "$response" -w '%{http_code}' "https://crates.io/api/v1/crates/entomatica/$version")" ||
    die "could not check crates.io for entomatica $version"
  case "$code" in
    200)
      jq -er --arg v "$version" '.version | select(.crate == "entomatica" and .num == $v and .yanked == false)
        | .checksum | select(test("^[0-9a-f]{64}$"))' "$response" || die "invalid or yanked entomatica $version"
      ;;
    404) echo missing ;;
    *) die "crates.io returned HTTP $code for entomatica $version" ;;
  esac
}

checksum() { sha256sum "$archive" | cut -d' ' -f1; }

if [[ "${1:-}" == pack ]]; then
  cargo package "${package[@]}"
  digest="$(checksum)"
  output sha256 "$digest"
  exit 0
fi

[[ -n "${RELEASE_TAG:-}" && "${RELEASE_TAG#v}" == "$version" ]] ||
  die "expected the GitHub release for entomatica $version"
response="$(mktemp)"
trap 'rm -f "$response"' EXIT

case "${1:-}" in
  check)
    remote="$(registry_checksum)"
    if [[ "$remote" != missing ]]; then
      [[ -z "${VERIFIED_SHA256:-}" || "$remote" == "$VERIFIED_SHA256" ]] ||
        die "published entomatica $version differs from the pre-release build"
      echo "entomatica $version is already on crates.io ($remote)"
      output publish false
      exit 0
    fi
    # A tag build has already compiled this exact archive. A direct GitHub
    # release or a manual retry needs its own full verification before auth.
    if [[ -n "${VERIFIED_SHA256:-}" ]]; then
      cargo package "${package[@]}" --no-verify
      [[ "$(checksum)" == "$VERIFIED_SHA256" ]] || die "archive differs from the pre-release build"
    else
      cargo package "${package[@]}"
    fi
    digest="$(checksum)"
    output sha256 "$digest"
    output publish true
    ;;
  publish)
    [[ -n "${CARGO_REGISTRY_TOKEN:-}" ]] || die "missing crates.io token"
    [[ "${VERIFIED_SHA256:-}" =~ ^[a-f0-9]{64}$ ]] || die "missing verified checksum"
    [[ "$(checksum)" == "$VERIFIED_SHA256" ]] || die "archive changed after verification"
    # Compilation already ran without credentials. Never repeat an ambiguous upload.
    cargo publish "${package[@]}" --no-verify
    for delay in 0 2 4 8 16; do
      if (( delay )); then sleep "$delay"; fi
      remote="$(registry_checksum)"
      if [[ "$remote" == missing ]]; then continue; fi
      [[ "$remote" == "$VERIFIED_SHA256" ]] || die "registry checksum differs from the verified archive"
      echo "Verified https://crates.io/crates/entomatica/$version ($remote)"
      exit 0
    done
    die "crates.io has not confirmed entomatica $version"
    ;;
  *) die "expected pack, check or publish" ;;
esac
