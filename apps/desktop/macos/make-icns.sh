#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Builds Kastio.icns from AppIcon.png (rendered by apps/assets/render.sh).
# Runs on a Mac: sips and iconutil ship with macOS. Commit the output.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
set_dir=$(mktemp -d)/Kastio.iconset
trap 'rm -rf "$(dirname "$set_dir")"' EXIT
mkdir "$set_dir"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$here/AppIcon.png" --out "$set_dir/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$here/AppIcon.png" --out "$set_dir/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o "$here/Kastio.icns"
