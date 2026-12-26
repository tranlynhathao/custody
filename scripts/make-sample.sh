#!/usr/bin/env bash
# Rebuilds demo/sample, demo/sample-log and demo/sample-rebuilt by running the whole workflow on
# a fresh service that uses the local test issuer and has a witness. CUSTODY_DATA is that
# service's data directory, WITNESS_DATA the witness's. .github/workflows/sample.yml sets both up.
set -euo pipefail
cd "$(dirname "$0")/.."

url=${CUSTODY_URL:-http://127.0.0.1:8080}
data=${CUSTODY_DATA:?set CUSTODY_DATA to the data directory of the running service}
witness=${WITNESS_DATA:?set WITNESS_DATA to the data directory of the witness}
server=${CUSTODY_SERVER:-cargo run -q -p custody-server --}
work=$(mktemp -d "${TMPDIR:-/tmp}/custody.XXXXXX")
# The recording is the footage with a synthetic voice over it (espeak-ng). The address it gives is
# made up; its place in the sound is what gets beeped out.
say() { espeak-ng -v en-gb -s 165 -w "$work/$1.wav" "$2"; }
say before "Unit seven, at the boating lake."
say address "The caller lives at 14 Willow Court."
say after "Two people are talking."
length() { ffprobe -v error -show_entries format=duration -of csv=p=0 "$work/$1.wav"; }
from=$(length before)
to=$(echo "$from + $(length address)" | bc)
footage=$work/footage.mp4
ffmpeg -loglevel error -i demo/footage/park.mp4 -i "$work/before.wav" -i "$work/address.wav" -i "$work/after.wav" \
  -filter_complex '[1:a][2:a][3:a]concat=n=3:v=0:a=1,apad[voice]' -map 0:v -map '[voice]' \
  -c:v copy -c:a aac -ar 44100 -b:a 64k -shortest -movflags +faststart "$footage"

token() { $server dev-token --data "$data" --user "$1" ${2:+--role "$2"}; }
sam=$(token sam supervisor) olga=$(token olga) auditor=$(token audrey auditor)
as() { local t=$1; shift; curl -sSf -H "Authorization: Bearer $t" "$@"; }
json() { local t=$1; shift; as "$t" -H 'Content-Type: application/json' "$@"; }
b64() { printf %s "$1" | base64; }

wait_for() { # item, kind
  for _ in $(seq 600); do
    state=$(as "$olga" "$url/api/items/$1/jobs" | jq -r "map(select(.kind == \"$2\")) | last | .status")
    case $state in done) return 0 ;; failed) echo "$2 failed" >&2; return 1 ;; esac
    sleep 1
  done
  return 1
}

json "$sam" -d '{"id":"2026-0412","kind":"incident","title":"Disturbance by the boating lake"}' "$url/api/cases"
json "$sam" -X PUT -d '{"role":"contributor"}' "$url/api/cases/2026-0412/members/olga"
location=$(as "$olga" -D - -o /dev/null -X POST -H 'Tus-Resumable: 1.0.0' \
  -H "Upload-Length: $(wc -c <"$footage" | tr -d ' ')" \
  -H "Upload-Metadata: case $(b64 2026-0412),filename $(b64 'unit-7 boating-lake.mp4'),filetype $(b64 video/mp4)" \
  "$url/uploads" | tr -d '\r' | awk 'tolower($1) == "location:" {print $2}')
as "$olga" -X PATCH -H 'Tus-Resumable: 1.0.0' -H 'Upload-Offset: 0' -H 'Content-Type: application/offset+octet-stream' \
  --data-binary "@$footage" "$url$location"
item=${location##*/}
wait_for "$item" preview
json "$olga" -X POST "$url/api/items/$item/detect" >/dev/null
wait_for "$item" detect
as "$olga" "$url/api/items/$item/regions" |
  jq -c --argjson from "$from" --argjson to "$to" '.found + {sound: [{from: $from, to: $to, beep: true}]}' >"$work/areas.json"
json "$olga" -X PUT --data-binary "@$work/areas.json" "$url/api/items/$item/regions"
json "$olga" -X POST "$url/api/items/$item/redactions" >/dev/null
wait_for "$item" render
copy=$(as "$olga" "$url/api/items/$item/jobs" | jq -r 'map(select(.kind == "render")) | last | .result_item')

mkdir -p demo/sample/content demo/sample-log demo/sample-rebuilt
as "$sam" "$url/api/log/checkpoint" >demo/sample/earlier.checkpoint
size=$(sed -n 2p demo/sample/earlier.checkpoint)
id=$(json "$sam" -d "{\"items\":[\"$item\",\"$copy\"],\"recipient\":\"District court, registry\",\"since\":[$size]}" \
  "$url/api/cases/2026-0412/exports" | jq -r .export_id)
as "$sam" "$url/api/exports/$id/bundle.tar" | tar -x -C "$work"
rm -f demo/sample/content/*
cp "$work/bundle.json" demo/sample/
cp "$work"/content/* demo/sample/content/
cp "$data/log.pub" demo/sample/log.pub
cp "$witness/witness.pub" demo/sample/witness.pub
as "$auditor" "$url/api/log/bundle" >demo/sample-log/bundle.json
# The same export as the holder of the log's key could forge it, with one line taken out.
node scripts/rebuild-log.mjs demo/sample-log/bundle.json demo/sample/bundle.json "$data/log.key" demo/sample-rebuilt/bundle.json
echo "original $item, hidden copy $copy, $(jq '.tracks | length' "$work/areas.json") areas, sound out from $from to $to s"

# A second recording, made by the camera stand-in and signed second by second while it "films"
# the same footage, with a key inside a TPM (here swtpm, a software one). Its export is a sample
# of its own.
record=${CUSTODY_RECORD:-cargo run -q -p custody-record --}
tpm=${TPM:?set TPM to the TCTI of a TPM whose maker the running service trusts}
maker=${TPM_CA:?set TPM_CA to the certificate of that maker}
camera_key=$work/camera.key
witness_url=${WITNESS_URL:-http://127.0.0.1:8090}
camera=$($record enrol --server "$url" --witness "$witness_url" --token "$sam" --tpm "$tpm" --name camera.example/unit-7 --key "$camera_key")
# It tells the witness its newest link too, beside the service.
said=$($record record --server "$url" --witness "$witness_url" --token "$olga" --key "$camera_key" --case 2026-0412 \
  --name unit-7-camera.ts --spool "$work/spool" --source demo/footage/park.mp4)
item=$(awk '/received as item/ {print $NF}' <<<"$said")
recording=$(awk '/^recording / {print $2}' <<<"$said")
wait_for "$item" preview
id=$(json "$sam" -d "{\"items\":[\"$item\"],\"recipient\":\"District court, registry\"}" \
  "$url/api/cases/2026-0412/exports" | jq -r .export_id)
mkdir -p "$work/camera" demo/sample-camera/content
rm -f demo/sample-camera/content/*
as "$sam" "$url/api/exports/$id/bundle.tar" | tar -x -C "$work/camera"
cp "$work/camera/bundle.json" demo/sample-camera/
cp "$work/camera/content/$item" demo/sample-camera/content/
cp "$data/log.pub" demo/sample-camera/log.pub
cp "$witness/witness.pub" demo/sample-camera/witness.pub
printf '%s\n' "$camera" >demo/sample-camera/camera.pub
cp "$maker" demo/sample-camera/tpm-maker.pem
curl -sSf "$witness_url/recordings/$recording" >demo/sample-camera/heard.link
# One picture of each second, for the page to show. It is not evidence and nothing checks it.
ffmpeg -loglevel error -y -i "$work/camera/content/$item" -vf 'fps=1:round=down,scale=160:-2,tile=8x1' \
  -frames:v 1 -q:v 4 demo/sample-camera/seconds.jpg
echo "recording $item: $(jq '.items[0].links | length' demo/sample-camera/bundle.json) links"
