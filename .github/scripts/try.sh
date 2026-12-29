#!/usr/bin/env bash
# Checks converto's version and converts one small folder: try.sh <program> <version>
set -euo pipefail

program="$1"
version="$2"

reported="$("$program" --version)"
if [ "$reported" != "converto $version" ]; then
  echo "::error::$program is $reported, not $version"
  exit 1
fi

folder="$(mktemp -d)/Holiday"
mkdir "$folder"
generate() {
  ffmpeg -v warning -f lavfi -i "$@" 2>&1 | sed 's/^/::warning::/'
}
generate testsrc=size=320x240:rate=10:duration=1 "$folder/animation.gif"
generate mandelbrot=size=640x480:start_scale=0.3 -frames:v 1 -update 1 "$folder/photo.png"
generate testsrc2=size=320x240:duration=1 -c:v libx264 -crf 1 -pix_fmt yuv420p "$folder/video.mp4"

"$program" "$folder" --images jxl --videos h265 --originals keep --mode fast < /dev/null

cd "$folder (converted)"
ls -l animation.webp photo.jxl video.mp4
