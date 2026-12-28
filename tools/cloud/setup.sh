#!/usr/bin/env bash
# Gets a cloud machine (Ubuntu 24.04, x86-64, as root) ready to work on Entomatica and to try its sidebar
# in a real editor without a screen. How to use it: docs/cloud-sessions.md
#
# What it adds to the Rust, Node and Chrome that are there already:
#   /opt/vscodium           VSCodium, checked against the checksum below
#   /opt/entomatica-tools   playwright-core, which drives the editor and the board's page
#   xvfb and the libraries an editor's window needs
#
# It always ends with 0, because a cloud session whose setup fails does not start. What did not work is
# said in /opt/entomatica-tools/setup.txt, and tools/cloud/editor.js names what it is missing.
set -u
CODIUM=1.143.17232
CODIUM_SHA256=ca1895aa040bd91a09c709d79eac7862d8c1aa0237fdc25b503deeb8bcd87efd
PLAYWRIGHT=1.66.1   # as in .github/workflows/ci.yml

mkdir -p /opt/entomatica-tools
report=/opt/entomatica-tools/setup.txt
: > "$report"
said() { echo "$1" | tee -a "$report"; }

libraries() {
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends xvfb xauth libgtk-3-0t64 libnss3 libasound2t64 libgbm1 \
    libxkbfile1 libsecret-1-0 libxss1 libxtst6 fonts-dejavu-core >/dev/null \
    && said "ok      screen and window libraries" || said "FAILED  screen and window libraries"
}

editor() {
  if [ -x /opt/vscodium/codium ]; then said "ok      VSCodium was here already"; return; fi
  local file=/tmp/vscodium.tar.gz
  if curl -fsSL --retry 3 -o "$file" "https://github.com/VSCodium/vscodium/releases/download/$CODIUM/VSCodium-linux-x64-$CODIUM.tar.gz" \
    && echo "$CODIUM_SHA256  $file" | sha256sum -c --quiet - \
    && mkdir -p /opt/vscodium && tar -xzf "$file" -C /opt/vscodium; then
    said "ok      VSCodium $CODIUM"
  else
    said "FAILED  VSCodium $CODIUM"
  fi
  rm -f "$file"
}

driver() {
  npm install --prefix /opt/entomatica-tools --ignore-scripts --no-audit --no-fund --silent "playwright-core@$PLAYWRIGHT" \
    && said "ok      playwright-core $PLAYWRIGHT" || said "FAILED  playwright-core $PLAYWRIGHT"
}

libraries & editor & driver &
wait
exit 0
