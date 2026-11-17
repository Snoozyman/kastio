<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Installing the Kastio receiver on an LG TV

Kastio needs a receiver app on the TV before the first cast. The TV has nothing built in, and the receiver is not in the LG Content Store yet, so it is installed by hand once. Supported: LG TVs with webOS 22 (webOS 7) and later.

There are two receivers. Install both if you can:

| App | Id | What it is |
| --- | --- | --- |
| Kastio receiver (native) | `app.kastio.receiver.native` | Plays through the TV's hardware decoder, about 0.1 s behind the phone. The phone uses it whenever it is installed. |
| Kastio receiver | `app.kastio.receiver` | Runs in the TV's browser engine, about 1 s behind the phone. The fallback where the native one cannot run. |

Both show as "Kastio" on the TV's home screen.

## With Homebrew Channel (rooted TVs)

1. In Homebrew Channel, open **Settings** and choose **Add repository**.
2. Enter the repository URL: `<base-url>/apps.json` (the address the release is hosted at).
3. Back in the app list, install **Kastio receiver (native)** and **Kastio receiver**.

Updates appear in Homebrew Channel like any other app.

## With Developer Mode

1. Install **Developer Mode** from the LG Content Store and sign in with an LG developer account. Turn **Dev Mode Status** on (the TV restarts) and then **Key Server** on.
2. On a computer, install LG's `ares-cli` tools and add the TV: `ares-setup-device`, then `ares-novacom --device <name> --getkey` with the passphrase the TV shows.
3. Download the `.ipk` files from the release and install them:

   ```sh
   ares-install --device <name> app.kastio.receiver.native_<version>_arm.ipk
   ares-install --device <name> app.kastio.receiver_<version>_all.ipk
   ```

The Developer Mode session must be renewed in the Developer Mode app from time to time, or the TV removes the apps.

Not yet tested: the native receiver under Developer Mode without root. It was tested on a rooted webOS 22 TV.

## First cast

The first time a phone casts to the TV, the TV asks whether to allow Kastio. Accept with the remote; later casts start without asking.

## For maintainers: building a release

```sh
cargo xtask webos-repo https://<host>/<path>/
```

builds both receivers and writes `dist/webos-repo/`: `apps.json`, one manifest per app, the `.ipk` files and icons, with absolute URLs under the base URL. Upload the whole folder to that URL (for example a GitHub release for the files plus GitHub Pages, or any static HTTPS host). The hashes in the manifests describe these exact `.ipk` files, so regenerate the folder for every release.
