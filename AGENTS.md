# AGENTS.md — Kastio

Instructions for AI coding agents working in this repository. `CLAUDE.md` imports this file.

## What this project is

Kastio is an Android-to-LG-TV screen and audio casting system.

- **Android sender**: a Quick Settings tile, a home-screen widget and one settings screen. Captures screen and audio, encodes H.264 and AAC-LC.
- **webOS receiver**: a single full-screen web app for webOS TV 22 and later (Chromium 87).
- **Shared Rust core**: one implementation of the transport protocol, used natively on Android (through a C ABI and JNI) and as WebAssembly on the TV.

## Names

- Product: Kastio. Android package `app.kastio.sender`, webOS app id `app.kastio.receiver`.
- Crates are `kastio-*`, C symbols are `kastio_*` and `KASTIO_*`, the header is `kastio.h`.
- The wire protocol keeps neutral `cast` identifiers (`cast://`, `cast.v1`, `cast-auth-v1`). Do not rename those.

## Licensing

| Path | Licence (SPDX) |
| --- | --- |
| `spec/`, `crates/`, `bindings/`, `tools/`, `xtask/` | `MIT OR Apache-2.0` |
| `apps/` | `GPL-3.0-or-later` |

- Put an SPDX identifier at the top of every source file and declare the licence in every package manifest.
- Root files: `LICENSE-MIT`, `LICENSE-APACHE`, `apps/LICENSE` (GPL-3.0), `TRADEMARKS.md` (the name Kastio and the icon are reserved; forks must rename).
- Code under `crates/` and `bindings/` must never depend on anything under `apps/`, and must not take GPL dependencies. Run `cargo deny check licenses` in `cargo xtask check`.
- Do not copy code from other projects without checking its licence and asking first.

## Monetization (Android app)

- Free download. Without the unlock, a cast session ends after 10 minutes. Keep the limit in one named constant.
- One non-consumable in-app purchase through Google Play Billing removes the limit. Support restore.
- Two Gradle product flavours: `play` (billing library and session limit) and `foss` (no billing library, no limit). The billing library must not be referenced outside the `play` source set.
- The settings screen has an Unlock row: state, buy, restore. The `foss` flavour hides it.
- The webOS receiver and all Rust crates contain no purchase logic.
- The unlock is honour-based by design. Do not add obfuscation, licence servers or tamper checks.

## Sources of truth

Read both before writing code.

| File | Authority over |
| --- | --- |
| `spec/protocol.md` | The wire format, messages, state machine, authentication bytes. The "MVP profile" section says what to implement now. |
| `docs/plan.md` | Scope, architecture, crate layout, C ABI rules, roadmap phases and gates. |

If code and spec disagree, the spec wins. If the spec is wrong or incomplete, stop and ask (see below); do not silently diverge.

## Skills

- **Use the `rust-best-practices` skill for all Rust work**: writing, reviewing and refactoring any code under `crates/`, `tools/` and `xtask/`. Load it before the first Rust change in a session.
- If that skill is not available in your environment, say so before proceeding, then follow standard idiomatic Rust (rustfmt, clippy with warnings denied, no `unwrap` in library code).

## Ask when unsure

Stop and ask the user, with a recommendation and the alternatives, instead of guessing, when:

- The spec or plan is ambiguous, silent or self-contradictory on something that affects behaviour.
- A change would alter the wire format, a control message, the state machine or the authentication bytes.
- A change would alter the public C ABI (`kastio.h`).
- Work would go beyond the MVP scope in `docs/plan.md`, or drop something from it.
- You want to add a dependency that is large, unmaintained, or not permissively licensed.
- A step needs a real phone or TV, an LG developer account, or any credential.
- You are about to make a decision that is expensive to reverse (repo layout, build system, package names).

Format: state what is unclear, give your recommended option first with one line of reasoning, list the alternatives, then wait. Small, reversible choices do not need a question: decide, and note the decision in the pull request description.

Ask before changing any licence file, licence field or the Play Billing exception notice.

## How to work

1. Work one roadmap phase at a time, in the order in `docs/plan.md`.
2. At the end of each phase, run its gate check, report the result, and stop for confirmation before starting the next phase.
3. Gates that need hardware (a WebAssembly module loading on a webOS 22 TV, phone-to-TV streaming, the 60 minute soak) cannot be run by you. Prepare exact step-by-step instructions for the user, and wait for their result.
4. Anything in the plan marked "verify" (TV discovery and the SSAP launch calls) comes from community implementations. Treat it as a hypothesis: research it, implement it behind a small interface, and ask the user to confirm on a real TV.
5. Keep changes small. One logical change per commit, with tests in the same commit.
6. Commit messages: a one-line subject `<type>: <message>`, lowercase, with type one of
   `add`, `fix`, `refactor`, `remove`, `perf`, `docs`, `test`, `style`, `build`, `ci`,
   `chore`, `revert`. A `fix` names the commit that caused the bug (`fix: … caused by #<hash>`).
   Add a body of 2 to 4 lines only when the subject cannot explain the change. Keep the
   `Co-Authored-By` trailer last.
7. Commits in a pull request carry a DCO `Signed-off-by` line (`git commit -s`), put before
   the `Co-Authored-By` trailer; the DCO check fails without it. `CONTRIBUTING.md` says
   which licence a contribution takes.

## Repository layout

```
spec/                 protocol spec and golden test vectors
crates/kastio-proto/    sans-I/O protocol core
crates/kastio-transport/ Tokio I/O (WebSocket)
crates/kastio-ffi/      C ABI and generated kastio.h
crates/kastio-wasm/     WebAssembly build of the core
crates/kastio-media/    Annex B and fMP4 helpers
bindings/android/     Kotlin and JNI wrapper (AAR)
bindings/web/         TypeScript wrapper (npm package)
apps/android-sender/  Quick Settings tile and settings screen
apps/webos-receiver/  the TV app (.ipk)
apps/ios-receiver/    the iPad receiver over USB (xtool, Swift)
tools/                test-sink, netsim, vector generator
xtask/                build orchestration
```

Dependencies point downward only: apps → bindings → crates → `kastio-proto`.

## Hard rules for the Rust code

- `kastio-proto` is sans-I/O. It must not depend on `tokio`, open sockets, spawn threads, or read the clock. Time is passed in as an argument. It must compile for `wasm32-unknown-unknown`.
- `unsafe` is allowed only in `kastio-ffi`, the JNI wrapper, the native webOS receiver's `ndl.rs` and `sdl.rs` (runtime-loaded system libraries), the desktop app's `send/hwenc.rs` (FFmpeg VAAPI frames, allowed 2026-12-03), and its `hwdec.rs` (FFmpeg D3D11 decoding on Windows, allowed 2026-12-06). Every `unsafe` block has a `// SAFETY:` comment.
- No panic may cross the FFI boundary. Every exported function wraps its body in `catch_unwind` and returns a status code.
- No `unwrap`, `expect` or `panic!` in library code paths that handle input from the network or from the host app. Malformed input is an error value, never a crash.
- Every wire-format change comes with updated golden vectors in `spec/` and a spec edit in the same commit, and only after the user has approved it.
- `kastio.h` is generated by cbindgen and checked in. Never edit it by hand.
- Before every commit: `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.

## Rules for the apps

- **Android**: Kotlin, minimum API 29. No UI beyond the tile, the home-screen widget, the capture-consent flow, the "Play on TV" share dialog and one settings activity. The Rust library owns networking; Kotlin owns capture and encoding.
- **webOS**: plain TypeScript, no UI framework, output must run on Chromium 87 (webOS 22) and Chromium 85 (Samsung Tizen 6.5, the same app packaged by `cargo xtask tizen`). Detect features at runtime; do not sniff versions.
- Do not add app frameworks (Tauri, Flutter, React Native, Enact) without asking.

## Build commands

`cargo xtask` is the single entry point. Create these tasks in the Foundations phase and keep this list current.

```
cargo xtask check      fmt, clippy, tests, kastio.h freshness, C smoke test (ASan), licences
cargo xtask android    native libraries for all ABIs, the AAR and the debug APK (with lint)
cargo xtask android-release  signed foss release APK in dist/ (KASTIO_KEYSTORE, KASTIO_KEYSTORE_PASSWORD, KASTIO_KEY_ALIAS)
cargo xtask webos      WebAssembly module plus the .ipk
cargo xtask tizen      WebAssembly module plus the unsigned Samsung .wgt
cargo xtask webos-native  native receiver for webOS TVs plus its .ipk (webOS toolchain required)
cargo xtask webos-repo <base-url>  both receivers plus a Homebrew Channel repository in dist/webos-repo
cargo xtask macos      Kastio.app and a .dmg in dist/macos (on a Mac with Homebrew FFmpeg)
cargo xtask linux      the desktop app plus its FFmpeg as a tarball, and an AppImage with KASTIO_APPIMAGETOOL (patchelf required)
cargo xtask ios        the iPad receiver (.ipa) in dist/ios, with xtool on Linux or a Mac
cargo xtask windows    the desktop app plus its FFmpeg DLLs as a zip in dist/ (on Windows, FFMPEG_DIR set)
cargo xtask version [<x.y.z> | --check <tag>]  print, check or set the one version every app carries
cargo xtask header     regenerate kastio.h with cbindgen
cargo xtask valgrind   run the C smoke test against kastio.h under valgrind
cargo xtask vectors    regenerate golden vectors (requires an approved spec change)
```

## Out of scope until after the MVP

QUIC and raw TCP bindings, session resume, payload encryption, WebCodecs playback, Opus, HEVC, mid-session renegotiation, Apple and desktop packages beyond those `cargo xtask` builds today (the iPad `.ipa` ships unsigned since 2026-12-05), freezing the C ABI, LG Content Store release. Do not start on these without being asked.
