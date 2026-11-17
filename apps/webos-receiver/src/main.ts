// SPDX-License-Identifier: GPL-3.0-or-later

// The Kastio receiver: one full-screen page. It shows "Connecting to" and
// the phone's name, then the stream, or an error, and closes itself when the
// cast ends so the TV returns to what it showed before.

import { CastSession, type LaunchParams, type SinkEvent, loadCore } from "../../../bindings/web/src/index";
import wasm from "../../../bindings/web/pkg/kastio_wasm_bg.wasm";
import { Player } from "./player";

/** webOS remote's Back key. */
const KEY_BACK = 461;
/** How long the end-of-cast message stays before the app closes. */
const CLOSE_AFTER_BYE_MS = 1500;
const CLOSE_AFTER_ERROR_MS = 6000;

interface PalmSystemLike {
  launchParams?: string;
}

const status = document.getElementById("status") as HTMLElement;
const info = document.getElementById("info") as HTMLElement;
const video = document.getElementById("video") as HTMLVideoElement;

let session: CastSession | null = null;
let player: Player | null = null;
let currentUri: string | null = null;
/** Callbacks from a session replaced by a newer one are ignored. */
let generation = 0;
let closeTimer: ReturnType<typeof setTimeout> | null = null;

function show(text: string): void {
  status.textContent = text;
  status.hidden = false;
}

function parseParams(raw: unknown): LaunchParams | null {
  let value = raw;
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return null;
    }
  }
  const p = value as Partial<LaunchParams> | null;
  return p && typeof p.uri === "string" && typeof p.token === "string" ? { uri: p.uri, token: p.token } : null;
}

/**
 * "Play this URL" mode: the phone shares a stream it found (HLS, DASH or
 * MP4) and the TV fetches and plays it itself, at full quality, while the
 * phone is free. Launch parameters `{"media": "https://..."}`.
 */
function mediaUrl(raw: unknown): string | null {
  let value = raw;
  if (typeof value === "string") {
    try {
      value = JSON.parse(value);
    } catch {
      return null;
    }
  }
  const media = (value as { media?: unknown } | null)?.media;
  return typeof media === "string" && /^https?:\/\//.test(media) ? media : null;
}

/** Remote keys while a shared stream plays. */
const KEY_OK = 13;
const KEY_LEFT = 37;
const KEY_RIGHT = 39;
const SEEK_S = 10;


function playMedia(url: string): void {
  info.hidden = true;
  show("Loading the stream…");
  video.onplaying = () => {
    status.hidden = true;
  };
  video.onwaiting = () => show("Buffering…");
  video.onerror = () => show(`This TV cannot play this stream (error ${video.error?.code ?? "?"}).`);
  video.onended = () => closeApp(CLOSE_AFTER_BYE_MS);
  video.src = url;
  video.play().catch((e) => show(`Cannot start the stream: ${String(e)}`));
}

function mediaKey(keyCode: number): void {
  if (keyCode === KEY_OK) {
    if (video.paused) void video.play();
    else video.pause();
  } else if (keyCode === KEY_LEFT) {
    video.currentTime = Math.max(0, video.currentTime - SEEK_S);
  } else if (keyCode === KEY_RIGHT) {
    video.currentTime += SEEK_S;
  }
}

/** webOS passes launch parameters as JSON; a desktop browser can use ?uri=&token=. */
function initialParams(): LaunchParams | null {
  const palm = (window as unknown as { PalmSystem?: PalmSystemLike }).PalmSystem;
  const fromPalm = parseParams(palm?.launchParams);
  if (fromPalm) return fromPalm;
  const query = new URLSearchParams(location.search);
  return parseParams({ uri: query.get("uri"), token: query.get("token") });
}

function capabilities() {
  const video = [];
  if (Player.supports('video/mp4; codecs="avc1.640028"')) {
    video.push({ codec: "h264", profile: "high", maxWidth: 1920, maxHeight: 1080, maxFps: 60 });
  }
  if (Player.supports('video/mp4; codecs="avc1.42E01F"')) {
    video.push({ codec: "h264", profile: "baseline", maxWidth: 1920, maxHeight: 1080, maxFps: 60 });
  }
  const audio = Player.supports('audio/mp4; codecs="mp4a.40.2"')
    ? [{ codec: "aac-lc", rates: [48000, 44100], channels: 2 }]
    : [];
  return { video, audio };
}

function closeApp(afterMs: number): void {
  if (closeTimer !== null) clearTimeout(closeTimer);
  closeTimer = setTimeout(() => window.close(), afterMs);
}

function describe(event: Extract<SinkEvent, { type: "closed" }>): string {
  switch (event.reason) {
    case "bye":
      return "Casting stopped on the phone";
    case "local":
      return "Casting ended";
    case "silence":
      return "The phone stopped responding";
    case "carrier":
      return event.message || "The connection to the phone was lost";
    case "error":
      return event.code === 1001 ? "This phone is not paired with this TV. Start casting again from the phone." : `Casting failed: ${event.message}`;
  }
}

function start(params: LaunchParams): void {
  info.hidden = true;
  // webOS can deliver the same launch twice; one session per connect URI.
  if (params.uri === currentUri) return;
  currentUri = params.uri;
  const gen = ++generation;
  const current = () => gen === generation;
  session?.close();
  player?.stop();
  if (closeTimer !== null) clearTimeout(closeTimer);
  show("Connecting to your phone…");
  const p = new Player(video);
  player = p;
  const s = new CastSession(params, { name: "LG TV", capabilities: capabilities() }, {
    onEvent: (event) => {
      if (!current()) return;
      console.info("kastio event", JSON.stringify(event));
      if (event.type === "peer") show(`Connecting to ${event.name}…`);
      if (event.type === "keyframe") p.onKeyframe(event.time);
      if (event.type === "state" && event.state === "streaming") status.hidden = true;
    },
    onSelect: (tracks) => tracks.some((t) => t.kind === "video" && t.codec === "h264"),
    onTracks: (v, a) => {
      p.setTracks(v, a).catch((e) => show(`This TV cannot play the stream: ${String(e)}`));
    },
    onVideo: (segment) => p.push("video", segment),
    onAudio: (segment) => p.push("audio", segment),
    onClosed: (event) => {
      p.stop();
      if (!current()) return;
      currentUri = null;
      show(describe(event));
      closeApp(event.reason === "bye" || event.reason === "local" ? CLOSE_AFTER_BYE_MS : CLOSE_AFTER_ERROR_MS);
    },
  });
  session = s;
  p.onNeedKeyframe = () => s.requestKeyframe();
  // For the web inspector (developer mode): kastio.player.debug().
  (window as unknown as { kastio: unknown }).kastio = { player: p, session: s };
  try {
    s.start();
  } catch (e) {
    show(`Cannot start: ${String(e)}`);
    closeApp(CLOSE_AFTER_ERROR_MS);
  }
  // Tell the phone how much is buffered; latency is measured on the phone side.
  const reporter = setInterval(() => {
    if (current()) s.report(p.lag() * 1000, 0, 0);
    else clearInterval(reporter);
  }, 1000);
}

async function main(): Promise<void> {
  const palm = (window as unknown as { PalmSystem?: PalmSystemLike }).PalmSystem;
  const media = mediaUrl(palm?.launchParams) ?? mediaUrl({ media: new URLSearchParams(location.search).get("media") });
  if (media) {
    document.addEventListener("keydown", (e) => {
      if (e.keyCode === KEY_BACK) closeApp(300);
      else mediaKey(e.keyCode);
    });
    document.addEventListener("webOSRelaunch", (e) => {
      const next = mediaUrl((e as CustomEvent).detail);
      if (next) playMedia(next);
    });
    playMedia(media);
    return;
  }
  try {
    await loadCore(wasm);
  } catch (e) {
    show(`This TV cannot run Kastio: ${String(e)}`);
    return;
  }
  document.addEventListener("keydown", (e) => {
    if (e.keyCode === KEY_BACK) {
      session?.close();
      closeApp(300);
    }
  });
  // A second cast while the app is open arrives as a relaunch.
  document.addEventListener("webOSRelaunch", (e) => {
    const params = parseParams((e as CustomEvent).detail);
    if (params) start(params);
  });
  const params = initialParams();
  if (params) {
    start(params);
  } else {
    // Opened from the home screen: explain how to cast until Back is pressed.
    info.hidden = false;
  }
}

void main();
