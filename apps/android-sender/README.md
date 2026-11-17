<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Kastio for Android

The sender app: a Quick Settings tile and one settings screen. It captures the screen and sound, encodes H.264 and AAC-LC, finds LG TVs on the Wi-Fi network and launches the Kastio receiver on them.

## Build flavours

| Flavour | Billing | Session limit | For |
| --- | --- | --- | --- |
| `play` | Google Play Billing | Free casts end after 10 minutes; one in-app purchase removes the limit | The build published on Google Play |
| `foss` | None | None | Builds from source |

`cargo xtask android` builds, tests and lints both, and fails if the `foss` build ever depends on the billing library.

## Licence

GPL-3.0-or-later (see `../LICENSE`), with an additional permission under section 7 that allows linking the Google Play Billing Library in the `play` flavour: see [LICENSE-EXCEPTION](LICENSE-EXCEPTION). The name Kastio and its icon are trademarks and are not covered by the licence; forks must rename (see `../../TRADEMARKS.md`).
