// SPDX-License-Identifier: GPL-3.0-or-later

// Plays fMP4 through Media Source Extensions and keeps the playhead at the
// live edge (plan: "webOS receiver").

import type { Segment } from "../../../bindings/web/src/index";

/** Stay this close to the newest buffered media, in seconds. */
const TARGET_LAG = 0.08;
/** Media older than this behind the playhead is removed. */
const KEEP_BEHIND = 10;
/** Video segments kept for diagnosis (init segment plus about 4 s). */
const CAPTURE_SEGMENTS = 120;

type Kind = "video" | "audio";

class Track {
  readonly queue: Segment[] = [];
  appended = 0;

  constructor(readonly buffer: SourceBuffer, private readonly onIdle: () => void) {
    buffer.addEventListener("updateend", () => this.flush());
    buffer.addEventListener("error", () => this.onIdle());
  }

  push(segment: Segment): void {
    this.queue.push(segment);
    this.flush();
  }

  flush(): void {
    if (this.buffer.updating) return;
    const next = this.queue.shift();
    if (!next) {
      this.onIdle();
      return;
    }
    try {
      this.buffer.appendBuffer(next);
      this.appended++;
    } catch (e) {
      // QuotaExceededError: drop old media and try once more.
      this.queue.unshift(next);
      this.trim(0);
      console.warn("append failed", e);
    }
  }

  /** Removes everything before `before` seconds, if not busy. */
  trim(before: number): void {
    const ranges = this.buffer.buffered;
    if (this.buffer.updating || ranges.length === 0) return;
    const start = ranges.start(0);
    const end = before > 0 ? before : ranges.end(ranges.length - 1) - 1;
    if (end > start + 0.5) this.buffer.remove(start, end);
  }

  end(): number | null {
    const ranges = this.buffer.buffered;
    return ranges.length > 0 ? ranges.end(ranges.length - 1) : null;
  }
}

export class Player {
  private readonly source = new MediaSource();
  private readonly opened: Promise<void>;
  private readonly tracks = new Map<Kind, Track>();
  private readonly pending = new Map<Kind, Segment[]>();
  private timer: ReturnType<typeof setInterval> | null = null;
  private started = false;
  /** The first video segments, for `kastio.player.dump()` in the inspector. */
  private readonly capture: Segment[] = [];

  constructor(private readonly video: HTMLVideoElement) {
    this.opened = new Promise((resolve) => {
      this.source.addEventListener("sourceopen", () => resolve(), { once: true });
    });
    video.src = URL.createObjectURL(this.source);
  }

  /** True if MSE can play this MIME type. */
  static supports(mime: string): boolean {
    return typeof MediaSource !== "undefined" && MediaSource.isTypeSupported(mime);
  }

  /** Creates the SourceBuffers. Segments pushed before this are kept. */
  async setTracks(video: string | null, audio: string | null): Promise<void> {
    await this.opened;
    for (const [kind, mime] of [["video", video], ["audio", audio]] as [Kind, string | null][]) {
      if (!mime) continue;
      const track = new Track(this.source.addSourceBuffer(mime), () => this.tick());
      this.tracks.set(kind, track);
      for (const segment of this.pending.get(kind) ?? []) track.push(segment);
      this.pending.delete(kind);
    }
    this.timer = setInterval(() => this.tick(), 100);
  }

  push(kind: Kind, segment: Segment): void {
    if (kind === "video" && this.capture.length < CAPTURE_SEGMENTS) this.capture.push(segment);
    const track = this.tracks.get(kind);
    if (track) {
      track.push(segment);
    } else {
      const list = this.pending.get(kind) ?? [];
      list.push(segment);
      this.pending.set(kind, list);
    }
  }

  /** State for the web inspector: `kastio.player.debug()`. */
  debug(): unknown {
    const ranges = (b: TimeRanges) =>
      Array.from({ length: b.length }, (_, i) => [b.start(i).toFixed(3), b.end(i).toFixed(3)]);
    const tracks: Record<string, unknown> = {};
    for (const [kind, t] of this.tracks) {
      tracks[kind] = { buffered: ranges(t.buffer.buffered), queued: t.queue.length, updating: t.buffer.updating, appended: t.appended };
    }
    const v = this.video as HTMLVideoElement & { webkitDecodedFrameCount?: number; webkitDroppedFrameCount?: number };
    return {
      readyState: this.source.readyState, started: this.started, pending: [...this.pending.keys()], tracks,
      element: { rs: v.readyState, t: +v.currentTime.toFixed(2), rate: v.playbackRate, paused: v.paused,
        decoded: v.webkitDecodedFrameCount, dropped: v.webkitDroppedFrameCount, error: v.error?.message ?? null },
    };
  }

  /** The captured video segments as base64, for offline analysis. */
  dump(): string {
    let binary = "";
    for (const segment of this.capture) {
      for (let i = 0; i < segment.length; i += 0x8000) {
        binary += String.fromCharCode(...segment.subarray(i, i + 0x8000));
      }
    }
    return btoa(binary);
  }

  /** Seconds of media buffered ahead of the playhead. */
  lag(): number {
    const end = this.edge();
    return end === null ? 0 : Math.max(0, end - this.video.currentTime);
  }

  stop(): void {
    if (this.timer !== null) clearInterval(this.timer);
    this.timer = null;
    this.video.pause();
  }

  /** The oldest time every track has media for. */
  private start(): number {
    let start = 0;
    for (const track of this.tracks.values()) {
      const ranges = track.buffer.buffered;
      if (ranges.length > 0) start = Math.max(start, ranges.start(0));
    }
    return start;
  }

  /** The newest time every track has media for. */
  private edge(): number | null {
    let edge: number | null = null;
    for (const track of this.tracks.values()) {
      const end = track.end();
      if (end === null) return null;
      edge = edge === null ? end : Math.min(edge, end);
    }
    return edge;
  }

  private tick(): void {
    const edge = this.edge();
    if (edge === null) return;
    const v = this.video;
    if (!this.started) {
      // Start once, near the newest media. Measured on webOS 22: with
      // frequent playbackRate changes and seeks to the live edge, the decoder
      // stopped after a few frames; with neither, it plays steadily.
      this.started = true;
      v.currentTime = Math.max(this.start(), edge - TARGET_LAG);
      v.play().catch((e) => console.warn("play() refused", e));
    }
    if (v.paused) v.play().catch(() => undefined);
    // Nothing is trimmed yet. Measured on webOS 22: SourceBuffer.remove()
    // during playback stalls the decoder for good, and with keyframes only on
    // request, removing old video would also remove the only keyframe. Memory
    // therefore grows with the cast; bounding it is open work for this phase.
    void KEEP_BEHIND;
  }
}
