# Screen Cast Transport Protocol — Spec v0.1

Nov 15, 2026 · @Mikko Tuomikoski

## Summary

The protocol sends one encoded frame per message behind a fixed 16-byte header, over any reliable two-way connection. WebSocket is the required carrier; QUIC and raw TCP are optional.

Four decisions shape the rest of the spec:

- **Raw encoded frames on the wire, not a container.** Each receiver wraps frames for its own decoder: fMP4 for MSE on webOS, nothing extra for MediaCodec, VideoToolbox or WebCodecs.
- **Media roles are separate from connection roles.** The source produces media and the sink plays it, but either one may be the side that listens for the connection.
- **Latest frame wins.** Nothing is retransmitted or queued for long. When the link backs up, the source drops frames and sends a fresh keyframe.
- **Negotiate, never assume.** H.264 and AAC-LC are the floor every implementation supports. Everything else is advertised in the handshake.

One change from the earlier plan: fMP4 muxing moves from the phone to the receiver, so the wire format no longer depends on what a browser can play.

## MVP profile

The first implementation builds only the subset below. Everything else in this spec stays valid but is not implemented until after the MVP.

| Area | MVP implements | Deferred |
| --- | --- | --- |
| Binding | WebSocket (`ws`) | WebTransport / QUIC, raw TCP, `wss` |
| Video | H.264 High profile, falling back to Baseline; 1920x1080 at 30 fps by default; a desktop source may offer 720p to 4K and 60 fps (approved 2026-12-03) | HEVC, AV1, 60 fps from phones |
| Audio | AAC-LC, 48 kHz stereo, 128 kbit/s | Opus |
| Control | `hello`, `auth`, `select`, `ready`, `ping`, `pong`, `stats`, `keyframe`, `error`, `bye` | `limit`, `pause`, `resume` |
| Congestion | The first three rows of the send-queue table: raise, cut, drop and re-key | Frame rate and resolution step-down |
| Session | `select` at the start, and mid-session `select` when the source's screen changes shape (approved 2026-11-17) | Session resume |
| Flags | KEY, CONFIG | DISCARDABLE |

Recommended decisions for the MVP:

- **Plain WebSocket is accepted on the local network.** Token authentication still applies. Payload encryption is the first security item after the MVP.
- **The source captures into a fixed 1920x1080 landscape frame.** A phone held in portrait appears pillarboxed. This avoids renegotiating resolution on every rotation.
  - **Desktop sources may pick the frame size (approved 2026-12-03).** A desktop source captures into a fixed 16:9 frame of 1280x720, 1920x1080, 2560x1440 or 3840x2160, chosen by the user, never larger than its own screen, and advertises it as its `maxWidth` and `maxHeight`; `select` keeps it within the sink's maximum as usual. A TV receiver may advertise up to 3840x2160. Nothing on the wire changes.
  - **Exception for desktop sinks (approved 2026-11-17).** A sink shown in a resizable window may receive the source's own screen shape instead: the source advertises its screen, in the orientation it has when the cast starts, scaled to fit the sink's maximum, as its `maxWidth` and `maxHeight`, and `select` picks that size as usual. Nothing on the wire changes. When the source's screen rotates during the cast, it sends a mid-session `select` with the new shape. TVs keep the fixed frame.
- **Starting bitrate is 6 Mbit/s**, with a floor of 1 Mbit/s and a ceiling of 12 Mbit/s. A desktop source scales the start and ceiling with its frame size and, by the square root, its frame rate (approved 2026-12-03); these limits are local and nothing on the wire changes.
- **A dropped connection ends the session.** The user taps the tile again.

## Goals and non-goals

The protocol must be implementable in a weekend on any platform that has a WebSocket library and a hardware video decoder.

**Goals**

- **Platform independent.** No dependency on Android, webOS or any vendor API. The spec uses only bytes, JSON and standard codecs.
- **Easy to adopt.** A minimal sink needs a WebSocket client, a JSON parser and about 200 lines of framing code.
- **Low latency.** Target 150 ms median glass-to-glass on 5 GHz Wi-Fi, with the transport itself adding under 20 ms.
- **Performant.** 16 bytes of overhead per frame, no payload copies required, no per-frame text parsing.
- **Carrier neutral.** The same messages run over WebSocket, QUIC or TCP without change.

**Non-goals for v0.1**

- Device discovery and app launch. The spec defines what they must hand over, not how they work.
- DRM-protected content.
- Internet or NAT traversal. The protocol assumes both devices share a local network.
- Raw multi-touch and keyboard input. The input back-channel (see "Input back-channel") carries pointer events only.
- Multiple sinks per session.

## Architecture

The protocol has three layers, and only the bottom one changes between platforms.

&#91;embedded content: protocol layers · 3 layers over 3 carriers\]

Read it top down: endpoints hand encoded frames to the session and framing layers, which never change. A binding maps those messages onto one carrier. Porting to a new platform means writing or reusing one binding, nothing above it.

Two role pairs are independent of each other:

- **Source and sink** describe media direction. The source captures and encodes; the sink decodes and renders.
- **Listener and dialer** describe who opens the connection. A TV web app can only dial out, so the phone listens. A native set-top receiver could listen instead.

## Transport bindings

A binding is valid if it delivers whole messages, in order per channel, in both directions. Every implementation supports the WebSocket binding; the others are negotiated.

| Binding | Status | Message boundary | Channels | Best for |
| --- | --- | --- | --- | --- |
| WebSocket (`ws`) | Required | One binary WebSocket message per protocol message | One connection, everything in order | TV web apps, browsers, first implementations |
| WebTransport / QUIC (`wt`) | Optional | One unidirectional stream per media message; one bidirectional stream for control | Independent streams, so a late frame never blocks the next | Lowest latency on busy Wi-Fi |
| Raw TCP (`tcp`) | Optional | 4-byte big-endian length prefix before each message | One connection, everything in order | Native receivers without a WebSocket stack |

Rules common to all bindings:

- The framing header and payload are byte-identical on every binding.
- Text frames are never used. Control messages travel as binary messages of type control.
- Compression at the carrier level (for example WebSocket permessage-deflate) is off. Media is already compressed and the CPU cost adds latency.
- On TCP-based bindings, Nagle's algorithm is disabled (`TCP_NODELAY`).
- A message is at most 4 MiB. A larger message is a protocol error.

On the QUIC binding, the source may reset a media stream it no longer wants delivered. That is the only form of partial reliability in v0.1; datagrams and fragmentation are deferred.

## Session lifecycle

A session goes from connection to first frame in five steps, with a target of under one second.

1. **Bootstrap (outside the protocol).** Discovery or a launch API gives the dialer a connect URI: `cast://<host>:<port>?b=ws&s=<session id>`. The pairing token travels with it, in the launch parameters or a QR code.
2. **Connect.** The dialer opens the carrier. On WebSocket the path is `/cast/v1` and the subprotocol is `cast.v1`.
3. **Hello.** Each side sends `hello` at once, without waiting for the other. It carries protocol version, role, device name, capabilities and an auth nonce.
4. **Select.** The source picks one video and one audio configuration both sides support and sends `select`. The sink answers `ready` when its decoders are set up.
5. **Stream.** The source sends a config message and a keyframe for each track, then frames as they are encoded.

During a session either side may send control messages at any time. The source may send a new `select` to change resolution or codec; the next video message is then a config followed by a keyframe.

A mid-session `select` keeps the session in Streaming: the source does not wait for `ready`, so media that did not change (usually audio) flows on without a gap. Control and media share one ordered carrier, so the sink always sees the `select` before the media it describes. Only tracks whose configuration changed start over, with a CONFIG then a KEY; their `seq` and counters carry on, and unchanged tracks continue as before. The sink answers `ready` with the new `selectId` once its decoders are set up, and the source accepts it without changing state. A `select` whose `selectId` does not increase is error 1003.

A session ends with `bye` from either side, followed by closing the carrier. A carrier that closes without `bye` is treated as a drop and may be resumed.

**State machine**

Both sides run the same states. A message that the current state does not accept is error 1003 and ends the session.

| State | Entered when | Accepts | Moves on when | Timeout |
| --- | --- | --- | --- | --- |
| Connected | Carrier opens; each side sends `hello` | `hello`, `error`, `bye` | Peer's `hello` arrives: go to Authenticating and send `auth` | 2 s |
| Authenticating | Both `hello` messages exchanged | `auth`, `error`, `bye` | Peer's `mac` verifies: go to Negotiating. A wrong `mac` is error 1001. | 2 s |
| Negotiating | Authentication done; source sends `select` | `select`, `ready`, `ping`, `pong`, `error`, `bye` | Sink's `ready` for the latest `selectId`: go to Streaming | 5 s |
| Streaming | `ready` received; source sends CONFIG then KEY per track | All media and control messages | `bye`, a fatal error, or 3 s of silence: go to Closed | 3 s without any message |
| Closed | Session over | Nothing | Carrier is closed | None |

A timeout in the first three states is error 1003, followed by closing the carrier. In Streaming, 3 s of silence closes the carrier without sending `error` or `bye`, since the peer is presumed gone; each side reports the timeout locally.

**Capabilities in `hello`**

```json
{
  "t": "hello",
  "ver": "0.1",
  "role": "sink",
  "name": "Living room TV",
  "nonce": "b64...",
  "session": "3f2a9c0e4b7d1a6f8e5c2b9d0a7f4e1c",
  "video": [
    { "codec": "h264", "profile": "high", "level": "4.2",
      "maxWidth": 1920, "maxHeight": 1080, "maxFps": 60 }
  ],
  "audio": [
    { "codec": "aac-lc", "rates": [48000, 44100], "channels": 2 },
    { "codec": "opus", "rates": [48000], "channels": 2 }
  ],
  "features": ["stats", "resume"]
}
```

Lists are in the sender's order of preference. The source chooses, because it knows what its encoder can produce.

## Wire format

Every message is a 16-byte header followed by a payload. All integers are unsigned and big-endian. Payload length comes from the carrier, so the header does not repeat it.

| Offset | Bytes | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `type` | `0x00` control, `0x01` video, `0x02` audio, `0x03` input |
| 1 | 1 | `flags` | Bit 0 KEY, bit 1 CONFIG, bit 2 DISCARDABLE. Bits 3 to 7 are zero. |
| 2 | 1 | `track` | Track number assigned in `select`. Zero for control. |
| 3 | 1 | `reserved` | Sent as zero, ignored on receipt |
| 4 | 4 | `seq` | Per-track counter, plus one per message, wraps at 2^32 |
| 8 | 8 | `pts` | Presentation time in microseconds on the source media clock. Zero for control. |

**Flags**

- **KEY**: the payload can be decoded without any earlier frame (an IDR picture for H.264). Every audio frame sets it.
- **CONFIG**: the payload is decoder configuration, not a frame. A sink that joins or resumes waits for CONFIG, then KEY.
- **DISCARDABLE**: no later frame depends on this one, so either side may drop it alone.

**Type ranges**

- `0x03` is the input back-channel, used only when both sides list the `input` feature.
- `0x04` to `0x7F` are reserved for future versions.
- `0x80` to `0xFF` are free for experiments and vendor extensions.

A receiver skips any message whose type it does not know. A gap in `seq` on a track tells the sink that frames were dropped upstream; if the gap was not DISCARDABLE frames, it waits for the next KEY.

## Media payloads

One message carries exactly one access unit: one encoded video picture or one encoded audio frame, with no container around it.

| Codec | Status | Frame payload | CONFIG payload |
| --- | --- | --- | --- |
| H.264 (`h264`) | Required | Annex B byte stream, one access unit | SPS and PPS in Annex B |
| HEVC (`hevc`) | Optional | Annex B byte stream, one access unit | VPS, SPS and PPS in Annex B |
| AV1 (`av1`) | Optional | One temporal unit of OBUs | Sequence header OBU |
| AAC-LC (`aac-lc`) | Required | One raw AAC frame, no ADTS header | AudioSpecificConfig |
| Opus (`opus`) | Recommended | One Opus packet, 10 or 20 ms | OpusHead |

**Video rules**

- No B-frames and no frame reordering. Decode order equals presentation order, so one timestamp is enough.
- The source sends CONFIG before the first KEY, and again whenever resolution, profile or codec changes.
- Parameter sets are also repeated in-band at the start of every KEY frame, so a decoder can recover from a keyframe alone.
- There is no fixed keyframe interval. Keyframes are sent at start, on request, and after the source drops frames.
- Rotation and resolution changes are a new `select`, then CONFIG, then KEY.

**Audio rules**

- 48 kHz stereo is the default. Other rates are used only if both sides list them.
- Audio is never dropped for congestion. It is small and its loss is far more noticeable than a skipped video frame.

Annex B was chosen because hardware encoders emit it directly and every decoder API either accepts it or converts it in a few lines. A sink that needs length-prefixed NAL units or fMP4 (as MSE does) converts on receipt.

## Timing and A/V sync

All tracks share one clock: the source stamps every frame with its capture time in microseconds, and the sink schedules playback from those stamps alone.

- **Media clock.** Monotonic, owned by the source, arbitrary starting value. Audio and video use the same clock, so sync needs no extra signalling.
- **Clock offset.** The sink estimates the offset between its clock and the source's from `ping` and `pong` round trips, taking the sample with the lowest round-trip time. This lets it report true end-to-end latency.
- **Playout delay.** The sink holds a small target buffer, 40 ms by default, and renders each frame at `pts + offset + target`. The source may suggest a different target in `select`.
- **Audio is the master.** Video frames are shown when the audio clock reaches their timestamp. A video frame more than 40 ms late is shown at once; more than 150 ms late, it is skipped.
- **Drift.** If the buffer grows past twice the target, the sink catches up by playing up to 5% faster or by skipping to the newest keyframe. It never lets latency accumulate.

A sink without a schedulable renderer, such as one using MSE, approximates this by keeping the playhead within the target of the buffered end and nudging playback rate.

## Latency and congestion control

The source keeps latency flat by watching how much encoded media is waiting to be sent, and it reacts before the queue becomes visible delay.

The main signal is **send-queue age**: the age of the oldest media message not yet handed to the network. It needs no cooperation from the sink and works on every binding.

| Send-queue age | Source action |
| --- | --- |
| Under 20 ms for 1 s | Raise bitrate by 5%, up to the negotiated maximum |
| Over 60 ms | Cut bitrate to 70% of the current value |
| Over 150 ms | Drop every queued video frame, cut bitrate to 50%, encode a keyframe |
| Over 500 ms for 3 s | Step down frame rate, then resolution, with a new `select` |

**Dropping rules**

- A DISCARDABLE frame may be dropped on its own.
- Dropping any other video frame means dropping every frame after it until the next KEY.
- CONFIG, control and audio messages are never dropped.
- On the QUIC binding the source resets the streams of dropped frames; on TCP bindings it removes them from its own queue before they are written.

**Sink feedback**

- The sink sends `stats` every 200 ms: last `seq` per track, frames decoded and skipped, buffer depth, decode time and measured end-to-end latency.
- The sink sends `keyframe` when its decoder reports an error or it has skipped frames. The source answers at most once per 500 ms.
- The sink may send `limit` to cap bitrate, resolution or frame rate, for example when its decoder is falling behind.

The thresholds are defaults. An implementation may tune them, but it must keep the order of escalation: bitrate, then frames, then frame rate, then resolution.

## Control messages

Control messages are UTF-8 JSON objects in a type `0x00` message, each with a `t` field naming the message. They are rare compared with media, so readability wins over size.

| `t` | Sent by | Purpose | Main fields |
| --- | --- | --- | --- |
| `hello` | Both | Open the session, advertise capabilities | `ver`, `role`, `name`, `nonce`, `video`, `audio`, `features` |
| `auth` | Both | Prove knowledge of the pairing token | `mac` |
| `select` | Source | Choose the configuration for each track | `tracks` (id, codec, width, height, fps, bitrate), `targetDelayMs` |
| `ready` | Sink | Decoders are set up for the last `select` | `selectId` |
| `ping` / `pong` | Both | Heartbeat and clock offset | `id`, `t0`, `t1` |
| `stats` | Sink | Periodic receiver report | `tracks` (id, seq, decoded, skipped), `bufferMs`, `decodeMs`, `latencyMs` |
| `keyframe` | Sink | Ask for a new KEY frame | `track` |
| `limit` | Sink | Cap what the source sends | `maxBitrate`, `maxWidth`, `maxHeight`, `maxFps` |
| `pause` / `resume` | Both | Stop and restart media without ending the session | none |
| `error` | Both | Report a problem | `code`, `message`, `fatal` |
| `bye` | Both | End the session cleanly | `reason` |

Example `select`:

```json
{
  "t": "select",
  "selectId": 1,
  "targetDelayMs": 40,
  "tracks": [
    { "id": 1, "kind": "video", "codec": "h264", "profile": "high",
      "width": 1920, "height": 1080, "fps": 60, "bitrate": 8000000 },
    { "id": 2, "kind": "audio", "codec": "aac-lc", "rate": 48000, "channels": 2,
      "bitrate": 128000 }
  ]
}
```

Bitrates are in bits per second, durations in milliseconds, and clock values in microseconds.

**Field reference**

All integers are non-negative and below 2^53, so they survive JSON parsers that use doubles. Fields not listed as optional are required.

| `t` | Fields |
| --- | --- |
| `hello` | `ver` string; `role` "source" or "sink"; `name` string, at most 64 characters; `nonce` base64 of 16 random bytes; `session` string, the session id from the connect URI; `video` array; `audio` array; `features` array of strings, may be empty |
| `auth` | `mac` base64 of 32 bytes |
| `select` | `selectId` integer, increasing from 1; `targetDelayMs` integer, optional, default 40; `tracks` array |
| `select` video track | `id` integer 1 to 255; `kind` "video"; `codec` string; `profile` string; `width`, `height`, `fps` integers; `bitrate` integer, bits per second |
| `select` audio track | `id` integer 1 to 255; `kind` "audio"; `codec` string; `rate` integer, Hz; `channels` integer; `bitrate` integer, bits per second |
| `ready` | `selectId` integer |
| `ping` | `id` integer; `t0` integer, sender clock in microseconds |
| `pong` | `id` and `t0` copied from the `ping`; `t1` integer, responder clock in microseconds at receipt |
| `stats` | `tracks` array of objects with `id`, `seq`, `decoded`, `skipped` integers; `bufferMs`, `decodeMs`, `latencyMs` integers |
| `keyframe` | `track` integer |
| `limit` | `maxBitrate`, `maxWidth`, `maxHeight`, `maxFps` integers, each optional; absent means no limit |
| `error` | `code` integer; `message` string; `fatal` boolean |
| `bye` | `reason` string, optional |

## Input back-channel

A sink with a touch screen or pointer may control the source's screen, as a mouse would (added 2026-12-06). It is optional: both sides list the feature `input` in `hello`, and only then does the sink send input messages. A source that cannot inject input leaves the feature out.

- **Who sends.** Only the sink, and only in Streaming. A source never sends them, and a sink ignores any it receives.
- **Header.** `type` `0x03`, `flags` zero, `track` zero. `seq` counts input messages, starting at 0. `pts` is the sink's clock in microseconds when the event happened; it orders events but is not mapped to the media clock.
- **Payload.** 10 bytes, big-endian:

| Offset | Bytes | Field | Meaning |
| --- | --- | --- | --- |
| 0 | 1 | `kind` | `1` move, `2` press, `3` release, `4` scroll |
| 1 | 1 | `button` | `1` primary, `2` secondary, `3` middle for press and release; `0` for move and scroll |
| 2 | 2 | `x` | Pointer position across the picture: `0` is the left edge of the first column, `65535` the right edge of the last |
| 4 | 2 | `y` | The same, from top to bottom |
| 6 | 2 | `dx` | Scroll only, signed (two's complement), in pixels of the picture in `select`; positive moves the view right. Zero otherwise. |
| 8 | 2 | `dy` | The same, positive moves the view down |

- **Positions** are in the picture as `select` sized it, so they do not depend on how large the sink draws it. Every event carries the position, and the source moves the pointer there before it presses, releases or scrolls.
- **Gestures** are the sink's business: it turns touches into these events, for example a tap into a move, a press and a release.
- **Lenient parsing.** A source skips an input message whose payload is shorter than 10 bytes or whose `kind` or `button` it does not know, and ignores bytes after the tenth. None of these end the session.

## Security

The baseline is mutual authentication with a pairing token; encryption depends on the binding. The threat model is other devices on the same Wi-Fi network.

- **Pairing token.** A random secret of at least 128 bits, created by the source for each pairing. It reaches the sink out of band: through the launch API or a QR code. A short typed PIN is too weak for this scheme and would need a password-authenticated key exchange, which v0.1 leaves out.
- **Mutual proof.** Each `hello` carries a random nonce. Each side replies with `auth`, whose `mac` is HMAC-SHA-256 over both nonces and its role, keyed with the token. The token itself never crosses the wire.
- **No media before auth.** Until both `auth` messages verify, only `hello`, `auth`, `error` and `bye` are accepted. A failed check closes the connection.
- **Session id.** The connect URI includes a one-time session id, so a stray device cannot attach to someone else's session.

**Exact authentication bytes**

- The pairing token is 32 random bytes. In the launch parameters it is base64url without padding.
- The session id is 16 random bytes written as 32 lowercase hex characters.
- Each nonce is 16 random bytes, sent as standard base64 with padding.
- The `mac` is HMAC-SHA-256 with the token bytes as key, over this message, concatenated with no separators other than the one shown:

```
"cast-auth-v1"        12 ASCII bytes
0x00                  1 byte
role                  1 byte: 0x01 if the sender of this mac is the source, 0x02 if the sink
source nonce          16 bytes
sink nonce            16 bytes
session id            32 ASCII bytes (the hex string)
```

- The result is 32 bytes, sent as standard base64 with padding. Verification uses a constant-time comparison.
- Launch parameters are a JSON object: `{"uri": "cast://192.168.0.20:47001?b=ws&s=<session id>", "token": "<token>"}`.

**USB profile**

A sink reached over a USB cable through a port forward that requires device pairing (Apple's usbmuxd, where `idevicepair` has paired the computer and the device) has no launch API or screen code to carry a token. On such a link the pairing is the trust, and both sides use fixed values:

- The sink listens on the loopback interface only, so no other machine can reach it except through the pairing-gated port forward; the source dials it. Other apps on the same device can still reach loopback, so the profile does not keep them out. Listening on any other interface with these values is not allowed.
- The pairing token is SHA-256 of the 17 ASCII bytes `cast-usb-v1 token`: `132a291b681ecceeffa7efffc250b2263e7ebbc273a860f33a643c0018ea9e98` in hex.
- The session id is the first 16 bytes of SHA-256 of the 19 ASCII bytes `cast-usb-v1 session`, as hex: `2f354077a3405dda5ee6c33579ae5417`.
- `hello` and `auth` are unchanged. With public values the `mac` proves nothing; it only keeps one code path.

**Encryption by binding**

- **WebTransport / QUIC** is always encrypted. A source with a self-signed certificate publishes its hash in the connect URI.
- **WebSocket and raw TCP** use TLS (`wss`) when the dialer can validate the listener's certificate. A TV web app usually cannot validate a phone's self-signed certificate, so v0.1 allows plain `ws` on the local network.
- On an unencrypted binding, the screen contents are visible to anyone who can capture traffic on that network. Sources should tell the user when a session is not encrypted.

Payload-level encryption keyed from the pairing token would close this gap on every binding. It is listed under open questions.

## Errors and reconnection

A dropped connection is detected within 3 seconds and resumed without repeating pairing.

- **Heartbeat.** Each side sends `ping` every second from the moment it enters Negotiating until the session closes. No `ping` is sent in Connected or Authenticating, where it would be out of order. Three seconds without any message from the peer means the connection is dead.
- **Resume.** After a drop, the dialer reconnects with the same session id and both sides repeat `hello` and `auth`. The source then sends `select`, CONFIG and a KEY frame. No old media is replayed.
- **Resume window.** The source keeps session state for 30 seconds. After that the session id is invalid and a fresh pairing is needed.
- **Backoff.** The dialer retries after 250 ms, 500 ms, 1 s, then every 2 s until the window closes.

| Code | Name | Fatal | Meaning |
| --- | --- | --- | --- |
| 1000 | `version` | Yes | No protocol version in common |
| 1001 | `auth` | Yes | Authentication failed or session id unknown |
| 1002 | `no-config` | Yes | No codec or resolution both sides support |
| 1003 | `protocol` | Yes | Malformed header, oversized message or message out of order |
| 2000 | `decode` | No | Decoder error; sink also sends `keyframe` |
| 2001 | `overload` | No | Sink cannot keep up; usually followed by `limit` |
| 2002 | `capture` | No | Source lost its capture permission or the screen is protected |

A fatal error is followed by `bye` and closing the carrier. Codes from 9000 are free for vendor use.

## Versioning and extensibility

Old and new implementations interoperate as long as they share a major version; everything else degrades by being ignored.

- **Version string.** `major.minor` in `hello`. Different major versions end the session with error 1000. The lower minor version of the two applies.
- **Unknown is ignored.** A receiver skips unknown message types, unknown control `t` values, unknown JSON fields and unknown `features` entries without error.
- **Reserved bits stay zero.** Senders write zero to reserved flag bits and the reserved byte. Receivers do not check them, so later versions can assign them.
- **Features gate behaviour.** Anything optional, such as `stats`, `resume` or a new binding, is used only if both sides list it in `features`.
- **Vendor space.** Control names and feature names starting with `x-`, message types from `0x80` and error codes from 9000 are never assigned by the spec.
- **Header size is fixed for 0.x.** A change to the 16-byte header is a new major version.

## Conformance and performance targets

An implementation conforms if it passes the checklist below. The latency figures are design targets to verify on real devices, not measurements.

| Stage | Budget |
| --- | --- |
| Capture to encoder input | 8 to 16 ms |
| Hardware encode | 5 to 15 ms |
| Framing, send queue and network | Under 20 ms |
| Receive and repackage | Under 5 ms |
| Hardware decode | 10 to 30 ms |
| Playout buffer and display | 40 to 70 ms |

That adds up to roughly 150 ms at 1080p60 on uncongested 5 GHz Wi-Fi. The TV's own picture processing can add more; game mode usually removes most of it.

**Other targets**

- Connect to first rendered frame: under 1 s.
- Recovery after a congestion drop: picture back within 500 ms.
- Framing overhead: under 1% of bitrate at 2 Mbit/s and above.
- Latency after 60 minutes of streaming: within 20 ms of latency at minute 1.

**Conformance checklist**

- [ ] Completes `hello`, `auth`, `select`, `ready` over the WebSocket binding
- [ ] Rejects a peer with a wrong pairing token before any media flows
- [ ] Sink plays H.264 with AAC-LC at 1080p30 from a reference source
- [ ] Source output plays on a reference sink
- [ ] Ignores an unknown message type, an unknown control message and unknown JSON fields
- [ ] Sink recovers from a `seq` gap by waiting for KEY and requesting a keyframe
- [ ] Source drops and re-keys when send-queue age passes 150 ms
- [ ] Handles a mid-session `select` that changes resolution
- [ ] Resumes after a 5 s network drop without new pairing
- [ ] Holds latency flat over a 60 minute session

A reference source and sink, plus recorded sessions to replay, should ship with the spec so that new platforms can test without the other device.

## Platform notes and open questions

Nothing below is part of the protocol; it shows how each platform maps onto it.

| Platform | Role | Carrier | Codec path |
| --- | --- | --- | --- |
| Android phone | Source, listener | Embedded WebSocket server (Ktor or similar) | MediaCodec emits Annex B directly; keyframe and bitrate changes through encoder parameters |
| LG webOS TV | Sink, dialer | Browser WebSocket | Repackage frames to fMP4 in JavaScript and feed MSE; use WebCodecs where the TV's web engine has it |
| Browser on a laptop | Sink, dialer | Browser WebSocket or WebTransport | WebCodecs decoder drawing to a canvas |
| Android TV or Fire TV | Sink, either | WebSocket or raw TCP | MediaCodec decoder to a Surface |
| iOS, tvOS, macOS | Either | WebSocket or raw TCP | VideoToolbox, after converting Annex B to length-prefixed NAL units |
| iPad over USB | Sink, listener on loopback, with the USB profile | WebSocket through usbmuxd (`iproxy`) | VideoToolbox, as above |
| Desktop or embedded Linux | Either | Any | FFmpeg or GStreamer |

On Android, the phone launches the webOS receiver through LG's SSAP launch call and passes the connect URI and pairing token as launch parameters.

**Open questions**

- [ ] Decided: the minimum is webOS TV 22 (Chromium 87). MSE is the main path. WebCodecs and WebTransport are expected only from webOS 24 and are used when detected at runtime.
- [ ] Should payload encryption (AES-GCM keyed from the pairing token) be required on plain `ws`, or stay optional?
- [ ] Is Opus in fMP4 playable through MSE on the target TVs, or is AAC-LC the only practical audio codec there?
- [ ] Does the protocol need a standard mDNS service name, or is discovery left fully to each product?
- [ ] Should v0.2 add QUIC datagrams with fragmentation for links with heavy loss?
- [ ] Is a typed-PIN pairing flow needed for sinks that cannot show or scan a QR code?
