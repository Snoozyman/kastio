// SPDX-License-Identifier: GPL-3.0-or-later

// Plays fMP4 through Media Source Extensions and keeps the playhead at the
// live edge (plan: "webOS receiver").

import type { Segment } from "../../../bindings/web/src/index";

/** Stay this close to the newest buffered media, in seconds. */
const TARGET_LAG = 0.08;
/** Jump to the edge when further behind than this. */
const MAX_LAG = 0.25;
/** Speed used to catch up when slightly behind. */
const CATCH_UP_RATE = 1.05;
/** Media older than this behind the playhead is removed. */
const KEEP_BEHIND = 10;

type Kind = "video" | "audio";

class Track {
  readonly queue: Segment[] = [];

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
    const track = this.tracks.get(kind);
    if (track) {
      track.push(segment);
    } else {
      const list = this.pending.get(kind) ?? [];
      list.push(segment);
      this.pending.set(kind, list);
    }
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
    const lag = edge - v.currentTime;
    if (!this.started || lag > MAX_LAG || lag < 0) {
      v.currentTime = Math.max(0, edge - TARGET_LAG);
      v.playbackRate = 1;
      if (!this.started) {
        this.started = true;
        v.play().catch((e) => console.warn("play() refused", e));
      }
    } else {
      v.playbackRate = lag > TARGET_LAG * 1.5 ? CATCH_UP_RATE : 1;
    }
    if (v.paused && this.started) v.play().catch(() => undefined);
    const cutoff = v.currentTime - KEEP_BEHIND;
    if (cutoff > 0) for (const track of this.tracks.values()) track.trim(cutoff);
  }
}
