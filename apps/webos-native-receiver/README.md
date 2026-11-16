<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Kastio native receiver for webOS

A native app that plays a cast with LG's NDL DirectMedia API: video goes straight to the hardware decoder, and AAC audio is decoded to PCM in software (NDL on webOS 5 and later does not take AAC). Measured on a webOS TV 22: about 20 to 50 ms behind the phone, against about 0.9 s with the MSE web receiver.

It installs through Developer Mode or Homebrew Channel like the web receiver. App id: `app.kastio.receiver.native`.

## Building

`cargo xtask webos-native` needs two things outside the repository.

1. **The webOS Homebrew toolchain**, `arm-webos-linux-gnueabi_sdk-buildroot-x86_64.tar.gz` from [openlgtv/buildroot-nc4](https://github.com/openlgtv/buildroot-nc4/releases), unpacked to `~/.cache/kastio/webos-toolchain/` (or set `KASTIO_WEBOS_TOOLCHAIN`).
2. **The TV's glibc for linking.** The toolchain's glibc 2.12 is older than Rust's standard library supports, so the binary links against the TV's own (2.31 on webOS 22). Copy these from a TV into `~/.cache/kastio/webos-sysroot/lib/` (or set `KASTIO_WEBOS_SYSROOT_LIB`): `libc.so.6`, `ld-linux.so.3`, `libpthread.so.0`, `libdl.so.2`, `librt.so.1`, `libm.so.6`, `libutil.so.1`, `libgcc_s.so.1`. Then add a `libc.so` linker script there that groups `libc.so.6`, the toolchain's `usr/lib/libc_nonshared.a` and `AS_NEEDED(ld-linux.so.3)`, and `lib*.so` symlinks for the others.

The output is `dist/app.kastio.receiver.native_<version>_arm.ipk`.

## On the TV

The receiver logs to `/tmp/kastio-native-receiver.log`. Launch parameters arrive as JSON in `argv[1]` (`uri`, `token`); a debug-only `ptsUnit` (`us`, `ns`, `ms`, `zero`) changes how timestamps are passed to NDL.
