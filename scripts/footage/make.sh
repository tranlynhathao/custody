#!/usr/bin/env bash
# Rebuilds demo/footage/park.mp4 and faces.json from scratch. Needs Blender and ffmpeg.
# Usage: scripts/footage/make.sh WORK_DIR
set -euo pipefail
cd "$(dirname "$0")/../.."
work=${1:?usage: make.sh WORK_DIR}
scripts/footage/fetch-avatars.sh "$work/rocketbox"
blender -b --factory-startup --python scripts/footage/render.py -- "$work/rocketbox" "$work/frames"
ffmpeg -loglevel error -y -framerate 15 -i "$work/frames/%04d.png" -c:v libx264 -preset slow -crf 26 \
  -pix_fmt yuv420p -map_metadata -1 -movflags +faststart -an demo/footage/park.mp4
cp "$work/frames/faces.json" demo/footage/faces.json
