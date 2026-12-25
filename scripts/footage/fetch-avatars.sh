#!/usr/bin/env bash
# Downloads the Microsoft Rocketbox files (MIT) that render.py uses, from one pinned commit,
# and checks their SHA-256. Usage: scripts/footage/fetch-avatars.sh TARGET_DIR
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
target=${1:?usage: fetch-avatars.sh TARGET_DIR}
base=https://raw.githubusercontent.com/microsoft/Microsoft-Rocketbox/0943055db6ec570bcef9f2c8b41c9e5467c808f9
mkdir -p "$target"
while read -r sum path; do
  file=$target/${path##*/}
  [ -f "$file" ] || curl -sSfL --retry 3 -o "$file" "$base/$path"
  echo "$sum  $file" | shasum -a 256 -c --quiet -
done <"$here/rocketbox.sha256"
curl -sSfL --retry 3 -o "$target/LICENSE" "$base/LICENSE.md" || curl -sSfL -o "$target/LICENSE" "$base/LICENSE"
