# Kastio iPad receiver

Plays a cast from the computer on an iPad over the USB cable. The iPad is the sink and listens on loopback; the computer dials it through usbmuxd (`iproxy`), using the fixed values of the spec's "USB profile". The trust is the usbmux pairing.

Status: phase I4. The desktop app casts to it (`kastio cast`, or the tray). H.264 is decoded by an `AVSampleBufferDisplayLayer` (VideoToolbox in hardware), AAC by an `AudioQueue`. Audio is the master clock, as the spec's "Timing and A/V sync" asks, and the app reports latency to the source with `kastio_sink_report`. It advertises up to 1920x1080 at 60 fps.

The first device is an iPad Air 1 (iOS 12.5.8), so the app targets iOS 12.2 and sticks to iOS 12 APIs. `ObjCSelfShim.swift` supplies `objc_opt_self`, which iOS 12's libobjc lacks.

## Build

On Linux or a Mac, with xtool set up (`xtool setup`; a free Apple ID works, and its profile lasts 7 days):

```bash
cargo xtask ios          # dist/ios/Kastio.ipa (a debug build; see xtask/src/ios.rs)
```

This builds `kastio-ffi` as a static library for `aarch64-apple-ios` and then the app with `xtool dev build --ipa`.

## Install

From a release: download `Kastio-<version>-ipad.ipa`. It is unsigned; the tool that installs it signs it with your Apple ID (xtool, as below, or AltStore or Sideloadly). Built here: `dist/ios/Kastio.ipa`.

1. Pair once: `idevicepair pair`, tap Trust on the iPad; `idevice_id -l` then prints its UDID.
2. `xtool install --usb Kastio-<version>-ipad.ipa` (or `dist/ios/Kastio.ipa`), then tap the Kastio icon. If it fails with a 409 "no current IOS devices", retry once: Apple registers the device a moment late (xtool issues #308, #339).
3. First install only: trust the developer under **Settings → General → Profiles & Device Management**.

The iPad shows "Kastio, Waiting for the computer". A tap shows or hides the status line at the bottom left; while a cast plays, a three-finger tap does.

## Touch controls the computer

When the computer can replay input (KDE Plasma on Wayland today), touches on the picture work its pointer: a tap clicks, a long press right-clicks, a one-finger drag drags (moving windows, selecting text), and a two-finger drag scrolls. Touches outside the picture are ignored.

## Casting from the desktop

Open the Kastio app on the iPad first, then on the computer:

```bash
kastio cast --list            # the iPad shows as "iPad (USB)"
kastio cast --tv iPad         # or pick it in the tray
```

The cast forwards the port with `iproxy` by itself. On KDE Plasma it adds a 1440x1080 display for the iPad (Display settings shows it while the cast runs); elsewhere the portal adds one at its own size, and `--screen mirror` mirrors a screen instead.

## Test clips without the desktop app (the I3 check)

1. On the computer: `iproxy 47001:47001` (older libusbmuxd: `iproxy 47001 47001`).
2. The small clip: `cargo run -p kastio-test-source -- --dial-usb 47001`.
   - The iPad plays a 160x90 test picture, scaled up, with sound.
   - The terminal's `latency` is no longer 0 ms after a few seconds.
3. A 1080p30 clip, to check the A7 decodes full HD:

   ```bash
   ffmpeg -f lavfi -i testsrc2=size=1920x1080:rate=30 -t 60 -c:v libx264 -profile:v high \
     -bf 0 -g 60 -pix_fmt yuv420p -b:v 8M -bsf:v h264_mp4toannexb -f h264 /tmp/clip1080.h264
   ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=48000" -t 60 -ac 2 -c:a aac -b:a 128k \
     -f adts /tmp/clip.aac
   cargo run -p kastio-test-source -- --dial-usb 47001 --video /tmp/clip1080.h264 --audio /tmp/clip.aac
   ```

   The test picture moves smoothly with a steady tone; the status line shows about 30 fps and few or no skipped frames.
4. Report back: the status line text for each clip (state, fps, latency, skipped, the `video:` and `audio:` lines), the terminal's last `latency`, and whether picture and sound play.

If there is no sound but the `audio:` line says `playing`, the queue may want the AAC configuration as a magic cookie; tell me and I will add it. If the app closes at once, collect the crash log with `idevicecrashreport -e -k .` and look for `KastioReceiver-*.ips`.
