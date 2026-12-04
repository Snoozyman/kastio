<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Contributing to Kastio

Thanks for helping. Bug reports, TV compatibility reports, fixes and docs are all welcome.

## Before you start

- **Bugs and TV reports:** open an issue with the matching form.
- **Small fixes** (typos, docs, obvious bugs): send a pull request directly.
- **Anything bigger** (a new feature, a new platform, a protocol change): open an issue first, so we can agree on the approach before you spend time on it. The project's scope and roadmap are in [`docs/plan.md`](docs/plan.md), and some things are deliberately out of scope for now.
- **Security problems:** do not open an issue. See [SECURITY.md](SECURITY.md).

## Licences of your contribution

The repository has more than one licence. Your contribution is licensed under the licence of the directory you change, the same way the existing code there is:

| Path | Licence |
| --- | --- |
| `spec/`, `crates/`, `bindings/`, `tools/`, `xtask/` | MIT OR Apache-2.0, at the user's choice |
| `apps/` | GPL-3.0-or-later |
| `apps/android-sender/` | GPL-3.0-or-later with the additional permission in [`apps/android-sender/LICENSE-EXCEPTION`](apps/android-sender/LICENSE-EXCEPTION) |

The additional permission for the Android app lets the Google Play build link Google's Play Billing library. By contributing to `apps/android-sender/` you grant that permission for your contribution too.

Code under `crates/` and `bindings/` must not depend on anything under `apps/`, and must not take GPL dependencies. Do not copy code from other projects without saying where it comes from and under which licence.

The name Kastio and its icon are not covered by these licences; see [TRADEMARKS.md](TRADEMARKS.md).

### Sign your commits off (DCO)

Every commit in a pull request needs a `Signed-off-by` line, which certifies the [Developer Certificate of Origin](https://developercertificate.org/): that you wrote the change, or otherwise have the right to submit it under the licence above.

```sh
git commit -s
```

adds the line from your Git name and email. To sign off commits you already made: `git rebase --signoff main`, then force-push your branch. A check on the pull request tells you if a commit is missing it.

## Building and testing

Everything goes through one entry point:

```sh
cargo xtask check     # fmt, clippy, tests, kastio.h freshness, C smoke test, licences
cargo xtask android   # native libraries, the AAR and the debug APK
cargo xtask webos     # the TV web receiver .ipk
cargo xtask linux     # the Linux desktop bundle
```

`AGENTS.md` lists every task. The desktop app on Linux needs the PipeWire, ALSA, VA-API and FFmpeg development packages; `.github/workflows/ci.yml` shows the exact Ubuntu set.

Before you push, run:

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --workspace
```

## Rules the code follows

[`AGENTS.md`](AGENTS.md) holds the project's rules for people and coding agents alike. The ones that most often matter in review:

- [`spec/protocol.md`](spec/protocol.md) is the authority on the wire format. A change to the wire format, the control messages or the authentication bytes needs an issue and agreement first, and comes with updated golden vectors in `spec/`.
- `kastio-proto` stays sans-I/O: no Tokio, sockets, threads or clock.
- No `unwrap`, `expect` or `panic!` on input from the network or the host app; `unsafe` only where `AGENTS.md` allows it, each block with a `// SAFETY:` comment.
- Every source file starts with an SPDX licence line.
- One logical change per commit, with its tests in the same commit.

### Commit messages

A one-line, lowercase subject `<type>: <message>`, with type one of `add`, `fix`, `refactor`, `remove`, `perf`, `docs`, `test`, `style`, `build`, `ci`, `chore`, `revert`. A fix names the commit that caused the bug when it is known: `fix: tile stays on after the tv turns off, caused by #1a2b3c4`.

## Pull requests

- Keep a pull request to one topic. Say what it changes and how you tested it, and on which devices if it needs real hardware.
- CI must pass. The maintainer may push small fixes to your branch before merging.
- Changes that only a real TV or phone can confirm may wait until someone has tested them on one.

## Automated replies

New issues get a first reply and labels from an automated assistant. It can be wrong; a maintainer reads every issue. Maintainers can also ask it for help in a comment with `@claude`.
