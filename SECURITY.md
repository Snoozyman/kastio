<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Security

## Reporting a problem

Please report security problems privately, through GitHub: [open a private advisory](https://github.com/Snoozyman/kastio/security/advisories/new). Do not open a public issue.

Include what is affected (which app or library, and version), how to reproduce it, and what an attacker could do. You will get a reply within a week. Once a fix is released, the advisory is published with credit to you, unless you prefer otherwise.

## Supported versions

Only the latest release gets fixes. The apps check for a newer release once a day.

## What is in scope

Kastio works on the local network, between devices of the same household. These are in scope:

- A device on the network, other than a paired sender, that can watch or inject a cast, or take control of a receiver.
- Crashes or memory-safety bugs triggered by network input in the receivers, the senders or the Rust libraries.
- The pairing and authentication described in [`spec/protocol.md`](spec/protocol.md) not holding as written.
- Problems in the release files themselves (for example a bundled library with a known vulnerability).

Out of scope: an attacker who already controls the phone, the computer or the TV; and the contents of a cast being readable on the local network, as the media streams are authenticated but not encrypted in this version (see [`docs/plan.md`](docs/plan.md)).
