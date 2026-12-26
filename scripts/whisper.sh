#!/usr/bin/env bash
# Builds whisper.cpp (MIT) as one program that needs no library of its own, and fetches its
# models (MIT). For tests, the measurement in bench/speech and anyone who wants the transcript.
#
#   scripts/whisper.sh DIR [MODEL...]   # DIR/build/bin/whisper-cli, DIR/models/
set -euo pipefail

dir=$1
shift
models=("${@:-base.en}")

# What is run is pinned by content, not by a name that could be moved to something else.
version=v1.9.6
commit=96ec4d9823e9d0211944172da35f9f29134af990 # v1.9.6
revision=5359861c739e955e79d9a303bcbc70fb988958b1
checksum() {
  case $1 in
    base.en) echo a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002 ;;
    small.en) echo c6138d6d58ecc8322097e0f987c32f1be8bb0a18532a3f88f734d1bbf9c41e5d ;;
    *) echo "no checksum is recorded for the model $1" >&2; return 1 ;;
  esac
}

[ -d "$dir/.git" ] || git clone --quiet --depth 1 --branch "$version" https://github.com/ggml-org/whisper.cpp "$dir"
[ "$(git -C "$dir" rev-parse HEAD)" = "$commit" ] || { echo "$dir is not whisper.cpp at $commit" >&2; exit 1; }
# Not for the processor of the machine that builds: the program is moved to others (an image, a
# cache), and there it would stop on an instruction they lack. On x86-64 it needs AVX2.
cmake -S "$dir" -B "$dir/build" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF \
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF > "$dir/configure.log"
cmake --build "$dir/build" --target whisper-cli -j 4 > "$dir/build.log" || { tail -50 "$dir/build.log" >&2; exit 1; }
mkdir -p "$dir/models"
for model in "${models[@]}"; do
  file="$dir/models/ggml-$model.bin"
  sum=$(checksum "$model")
  [ -f "$file" ] || curl -sSfL -o "$file" "https://huggingface.co/ggerganov/whisper.cpp/resolve/$revision/ggml-$model.bin"
  echo "$sum  $file" | sha256sum --check --quiet
done
