#!/usr/bin/env bash
# Builds whisper.cpp (MIT) as one program that needs no library of its own, and fetches its
# models (MIT). For tests, the measurement in bench/speech and anyone who wants the transcript.
#
#   scripts/whisper.sh DIR [VERSION] [MODEL...]   # DIR/build/bin/whisper-cli, DIR/models/
set -euo pipefail

dir=$1
version=${2:-v1.9.6}
shift $(($# > 1 ? 2 : 1))
models=("${@:-base.en}")

[ -d "$dir/.git" ] || git clone --quiet --depth 1 --branch "$version" https://github.com/ggml-org/whisper.cpp "$dir"
cmake -S "$dir" -B "$dir/build" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF > "$dir/configure.log"
cmake --build "$dir/build" --target whisper-cli -j 4 > "$dir/build.log" || { tail -50 "$dir/build.log" >&2; exit 1; }
mkdir -p "$dir/models"
for model in "${models[@]}"; do
  [ -f "$dir/models/ggml-$model.bin" ] || curl -sSfL -o "$dir/models/ggml-$model.bin" \
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$model.bin"
done
