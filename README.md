<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<p align="center"><img src="apps/assets/icon.svg" width="96" height="96" alt=""></p>

<h1 align="center">Kastio</h1>

<p align="center">Cast an Android phone, a Linux desktop or a Mac to an LG webOS TV, screen and sound, over your own Wi-Fi.<br>No account, no cloud, nothing leaves your network.</p>

<p align="center">
  <a href="https://snoozyman.github.io/kastio/">Website and setup</a> ·
  <a href="https://github.com/Snoozyman/kastio/releases/latest">Download</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

## How it works

You install a receiver on the TV once. After that, casting is one tap: the Quick Settings tile, the home-screen widget or **Play on TV** in the share menu on Android, or the tray or menu-bar icon on the desktop. The sender finds the TV on the network and starts the receiver; the first time, the TV asks you to allow it.

- **Native receiver:** plays through the TV's hardware decoder, about a tenth of a second behind.
- **Web receiver:** runs on every supported TV, about a second behind.
- **Sound too:** on Linux the TV appears as a sound output, so you choose which apps play on it.

## Install

Every file is on the [latest release](https://github.com/Snoozyman/kastio/releases/latest). The [website](https://snoozyman.github.io/kastio/) has the step-by-step setup.

| Where | Needs | How |
| --- | --- | --- |
| LG TV | webOS 22 (2022 models) or later | Homebrew Channel repository `https://snoozyman.github.io/kastio/apps.json`, or the `.ipk` with LG's Developer Mode. See [docs/install-tv.md](docs/install-tv.md). |
| Samsung TV *(experimental)* | Tizen 6.5 or later | The `.wgt` in Developer Mode. Untested on a real TV, reports welcome. |
| Android | Android 10 or later | The `.apk` from the release. |
| Linux | x86-64 with PipeWire | The AppImage or the tarball; on Arch, [`kastio`](https://aur.archlinux.org/packages/kastio) or [`kastio-bin`](https://aur.archlinux.org/packages/kastio-bin) from the AUR. |
| macOS | Apple silicon | The `.dmg`. Not notarised: open it the first time with right-click → Open. |

The apps check the release page once a day and tell you when there is a newer version. You can turn this off.

## Building

```sh
cargo xtask check     # fmt, clippy, tests and the other checks
cargo xtask android   # Android libraries and the debug APK
cargo xtask webos     # the TV web receiver
cargo xtask linux     # the Linux desktop bundle
```

[AGENTS.md](AGENTS.md) lists every task and the rules the code follows. The wire protocol is specified in [spec/protocol.md](spec/protocol.md); the architecture and roadmap are in [docs/plan.md](docs/plan.md).

| Path | What |
| --- | --- |
| `crates/` | The shared Rust core: protocol, transport, discovery, media helpers, C ABI and WebAssembly builds |
| `bindings/` | Kotlin (Android) and TypeScript (web) wrappers |
| `apps/` | Android sender, TV receivers, Linux and macOS desktop app |
| `spec/` | Protocol specification and golden test vectors |
| `tools/`, `xtask/` | Test tools and build orchestration |

## Contributing

Bug reports, TV compatibility reports and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first; commits need a DCO sign-off (`git commit -s`). Security problems go through [SECURITY.md](SECURITY.md).

## Licence

- The apps in `apps/` are under the [GNU GPL v3 or later](apps/LICENSE). The Android app adds a [permission to link Google Play Billing](apps/android-sender/LICENSE-EXCEPTION).
- The protocol, libraries and tools are under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your choice.
- The name Kastio and its icon are trademarks and not covered by these licences; forks must rename. See [TRADEMARKS.md](TRADEMARKS.md).

Kastio is not affiliated with LG Electronics, Samsung or Google.
