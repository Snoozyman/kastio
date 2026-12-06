<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Golden test vectors

`vectors.json` is the conformance data for the cast transport protocol v0.1. Use it to test an implementation in any language without the other device. Every hex string is a whole message: the 16-byte header followed by the payload.

| Key | Contents | How to use it |
| --- | --- | --- |
| `messages` | One example of every MVP control message, of video and audio media with each flag, and of input messages (with `pointer`, the payload's fields) | Parse `hex` and compare with `header` (and `json` for control). The Kastio encoder reproduces `hex` byte for byte; other encoders may order JSON keys differently. |
| `rejected` | Inputs with an `expect` of `error-1003`, `skip` or `accept` | `error-1003`: the message is malformed, so a session ends with error 1003. `skip`: an unknown type or control name, ignored. `accept`: valid despite extra fields or set reserved bits. |
| `auth` | Token, both nonces, session id, sender role and the expected `mac` | Compute the HMAC-SHA-256 from the spec's "Exact authentication bytes" and compare. |
| `sessions` | A recorded session between a source and a sink, with both configurations | See below. |

## Replaying a session

Each step has `atUs`, a time in microseconds on a clock both sides share, and either `from` or `do`:

- `{"from": "source", "hex": ...}`: a message the source sent. The sink receives it at the same time.
- `{"do": "open"}`: both sides start, each sending `hello`.
- `{"do": "timeout"}`: both sides run their timers.
- `{"do": "ready", "selectId": 1}`: the sink app reports its decoders ready.
- `{"do": "send", "track", "flags", "pts", "payload"}`: the source app hands over one encoded frame.
- `{"do": "close", "reason"}`: the source app ends the session.

To test one side, feed it every step addressed to it, then check that each message it sends equals the next step with its own `from`. The recording covers the handshake, select, ready, heartbeat with clock samples, stats, a 160 ms stall that makes the source drop two video frames and re-key, and `bye`.

## Regenerating

`cargo xtask vectors` rewrites `vectors.json` from the Kastio core. Run it only as part of an approved spec change, and commit the result with that change.
