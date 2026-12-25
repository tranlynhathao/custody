#!/usr/bin/env bash
# Against a running `docker compose up`: upload a video, wait for its preview (made by ffmpeg in
# its jail), export it, verify the bundle and the witness's signature offline.
set -euo pipefail

url=${CUSTODY_URL:-http://127.0.0.1:8080}
work=$(mktemp -d "${TMPDIR:-/tmp}/custody.XXXXXX")
cp "$(dirname "$0")/../demo/footage/park.mp4" "$work/footage.mp4"

token() { docker compose exec -T custody custody-server dev-token --user "$1" --role "$2"; }
sam=$(token sam supervisor)
api() { curl -sSf -H "Authorization: Bearer $sam" "$@"; }
b64() { printf %s "$1" | base64; }

case_id="smoke-$RANDOM$RANDOM"
api -H 'Content-Type: application/json' -d "{\"id\":\"$case_id\",\"kind\":\"traffic\",\"title\":\"smoke\"}" "$url/api/cases"

location=$(api -D - -o /dev/null -X POST -H 'Tus-Resumable: 1.0.0' \
  -H "Upload-Length: $(wc -c <"$work/footage.mp4" | tr -d ' ')" \
  -H "Upload-Metadata: case $(b64 "$case_id"),filename $(b64 footage.mp4),filetype $(b64 video/mp4)" \
  "$url/uploads" | tr -d '\r' | awk 'tolower($1) == "location:" {print $2}')
api -X PATCH -H 'Tus-Resumable: 1.0.0' -H 'Upload-Offset: 0' \
  -H 'Content-Type: application/offset+octet-stream' --data-binary "@$work/footage.mp4" "$url$location"

item=${location##*/}
for _ in $(seq 120); do
  state=$(api "$url/api/items/$item/jobs" | jq -r 'map(select(.kind == "preview")) | last | .status')
  case $state in done | failed) break ;; esac
  sleep 1
done
[ "$state" = done ] || { echo "the preview is $state" >&2; api "$url/api/items/$item/jobs" >&2; exit 1; }
export_id=$(api -H 'Content-Type: application/json' -d "{\"items\":[\"$item\"],\"recipient\":\"court\"}" \
  "$url/api/cases/$case_id/exports" | jq -r .export_id)
mkdir "$work/bundle"
api "$url/api/exports/$export_id/bundle.tar" | tar -x -C "$work/bundle"
cmp "$work/footage.mp4" "$work/bundle/content/$item"

docker compose exec -T custody cat /var/lib/custody/log.pub >"$work/log.pub"
docker compose exec -T custody cat /public/witness.pub >"$work/witness.pub"
cargo run -q -p custody-cli -- verify "$work/bundle" --key "$work/log.pub" --witness "$work/witness.pub"
