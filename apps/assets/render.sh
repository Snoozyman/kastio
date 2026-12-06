#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Renders the TV receivers' icons and info screen, the desktop tray
# icons, the macOS app icon and the iPad app icon, from the SVGs here.
# Needs rsvg-convert (librsvg) and ImageMagick. Run after editing an SVG and
# commit the outputs.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
apps="$here/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for dir in "$apps/webos-receiver/static" "$apps/webos-native-receiver/package"; do
    rsvg-convert -w 80 -h 80 "$here/icon.svg" -o "$dir/icon.png"
    rsvg-convert -w 130 -h 130 "$here/icon.svg" -o "$dir/largeIcon.png"
done
cp "$apps/webos-receiver/static/largeIcon.png" "$apps/webos-receiver/static/logo.png"
# The native receiver shows this with SDL_LoadBMP; SDL scales it to the screen.
rsvg-convert -w 960 -h 540 "$here/info.svg" -o "$tmp/info.png"
magick "$tmp/info.png" -colors 256 -compress RLE BMP3:"$apps/webos-native-receiver/package/info.bmp"
# The desktop app's tray icon, raw 64x64 RGBA for Icon::from_rgba.
rsvg-convert -w 64 -h 64 "$here/icon.svg" -o "$tmp/tray.png"
magick "$tmp/tray.png" -depth 8 RGBA:"$apps/desktop/assets/tray-64.rgba"
# macOS: the menu-bar template icon (44x44, 22 pt at 2x) and the 1024 px app
# icon that apps/desktop/macos/make-icns.sh turns into Kastio.icns on a Mac.
rsvg-convert -w 44 -h 44 "$here/tray-template.svg" -o "$tmp/template.png"
magick "$tmp/template.png" -depth 8 RGBA:"$apps/desktop/assets/tray-template-44.rgba"
rsvg-convert -w 1024 -h 1024 "$here/icon-macos.svg" -o "$apps/desktop/macos/AppIcon.png"
# The iPad receiver's icon: 1024 px with no transparency, as iOS wants; iOS
# rounds the corners itself.
rsvg-convert -w 1024 -h 1024 "$here/icon.svg" -o "$tmp/ios.png"
magick "$tmp/ios.png" -background "#22C1AC" -alpha remove -alpha off "$apps/ios-receiver/AppIcon.png"
# Windows: kastio.exe's icon, every size Explorer and the taskbar pick from.
for size in 16 24 32 48 64 128 256; do
    rsvg-convert -w "$size" -h "$size" "$here/icon.svg" -o "$tmp/ico-$size.png"
done
magick "$tmp"/ico-16.png "$tmp"/ico-24.png "$tmp"/ico-32.png "$tmp"/ico-48.png \
    "$tmp"/ico-64.png "$tmp"/ico-128.png "$tmp"/ico-256.png "$apps/desktop/windows/kastio.ico"
