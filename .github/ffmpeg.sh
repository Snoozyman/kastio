#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Builds the small FFmpeg that the Linux release bundles: only what the
# desktop app uses (H.264 and AAC decoding; H.264 encoding through x264,
# VA-API and NVENC; AAC encoding; scaling). The system's VA-API and the GPU
# drivers stay outside the bundle; NVENC is loaded at run time.
#
# Usage: ffmpeg.sh <prefix>
# Needs: build tools, nasm, pkg-config, the x264 and VA-API headers.
set -eu

FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
NV_HEADERS_VERSION=n13.1.15.0
NV_HEADERS_SHA256=2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7

prefix=$1
mkdir -p "$prefix"
prefix=$(cd "$prefix" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

curl -fsSL -o ffmpeg.tar.xz "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
echo "$FFMPEG_SHA256  ffmpeg.tar.xz" | sha256sum -c - > /dev/null
curl -fsSL -o nv.tar.gz "https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/$NV_HEADERS_VERSION.tar.gz"
echo "$NV_HEADERS_SHA256  nv.tar.gz" | sha256sum -c - > /dev/null

# NVENC's headers only; the driver library is opened at run time.
tar -xzf nv.tar.gz
make -s -C "nv-codec-headers-$NV_HEADERS_VERSION" PREFIX="$prefix" install > /dev/null

tar -xJf ffmpeg.tar.xz
cd "ffmpeg-$FFMPEG_VERSION"
PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" ./configure \
    --prefix="$prefix" \
    --enable-shared --disable-static \
    --enable-gpl \
    --disable-programs --disable-doc \
    --disable-autodetect --disable-everything \
    --disable-avdevice --disable-avfilter \
    --enable-libx264 --enable-vaapi --enable-ffnvcodec --enable-nvenc \
    --enable-decoder=h264,aac \
    --enable-encoder=libx264,h264_vaapi,h264_nvenc,aac \
    --enable-parser=h264,aac
make -s -j"$(nproc)"
make -s install
