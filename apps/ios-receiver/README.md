# Kastio iPad receiver

Plays a cast from the Kastio desktop app on an iPad over the USB cable. The iPad is the sink and listens on loopback; the computer dials it through usbmuxd (`iproxy`), using the fixed values of the spec's "USB profile". The trust is the usbmux pairing.

Status: phase I2 spike. The app links the Rust core, listens, accepts each `select` and counts the frames that arrive. It does not decode yet.

The first device is an iPad Air 1 (iOS 12.5.8), so the app targets iOS 12.2 and sticks to iOS 12 APIs. `ObjCSelfShim.swift` supplies `objc_opt_self`, which iOS 12's libobjc lacks.

## Build

On Linux or a Mac, with xtool set up (`xtool setup`; a free Apple ID works, and its profile lasts 7 days):

```bash
cargo xtask ios          # dist/ios/Kastio.ipa
```

This builds `kastio-ffi` as a static library for `aarch64-apple-ios` and then the app with `xtool dev build --ipa`.

## Phase I2 check (needs the iPad)

1. Pair once, if not done yet: `idevicepair pair`, tap Trust on the iPad, then `idevice_id -l` prints its UDID.
2. Install: `cd apps/ios-receiver && xtool dev run --usb`. If it installs but does not launch (older iOS), use `xtool install dist/ios/Kastio.ipa` from the repository root and tap the Kastio icon.
3. First launch only: trust the developer under **Settings → General → Profiles & Device Management**.
4. The iPad shows `ABI version: 0` and `listen 127.0.0.1:47001: ok`.
5. On the computer: `iproxy 47001:47001` (older libusbmuxd: `iproxy 47001 47001`), and in a second terminal `cargo run -p kastio-test-source -- --dial-usb 47001`.
6. Expected: the terminal prints `streaming`; the iPad shows `state: streaming`, a `select` with an H.264 track at 1920x1080, 30 fps and an AAC track, `ready status: 0`, and video and audio frame counts that keep rising. Stopping the test source returns the iPad to listening.

If the app closes at once, collect the crash log with `idevicecrashreport -e -k .` and look for `KastioReceiver-*.ips`.
