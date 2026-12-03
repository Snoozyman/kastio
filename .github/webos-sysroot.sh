#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Restores the TV's glibc that the native webOS receiver links against
# (see apps/webos-native-receiver/README.md) from the encrypted copy next to
# this script, for CI.
#
# Usage: webos-sysroot.sh <passphrase-file> <toolchain-dir> <out-dir>
# Then build with KASTIO_WEBOS_SYSROOT_LIB=<out-dir>.
set -eu

passphrase=$1
toolchain=$2
out=$3
here=$(cd "$(dirname "$0")" && pwd)

mkdir -p "$out"
gpg --batch --quiet --pinentry-mode loopback --passphrase-file "$passphrase" \
    --decrypt "$here/webos-sysroot.tar.xz.gpg" | tar -xJ -C "$out" --strip-components=1
out=$(cd "$out" && pwd)

# The linker script for -lc: the TV's libc, the toolchain's libc_nonshared
# and the TV's dynamic loader. Paths are absolute, so it is written here.
cat > "$out/libc.so" <<EOF
OUTPUT_FORMAT(elf32-littlearm)
GROUP ( $out/libc.so.6 $toolchain/arm-webos-linux-gnueabi/sysroot/usr/lib/libc_nonshared.a AS_NEEDED ( $out/ld-linux.so.3 ) )
EOF
