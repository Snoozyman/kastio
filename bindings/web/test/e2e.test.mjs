// SPDX-License-Identifier: MIT OR Apache-2.0
//
// End to end: the WebAssembly sink, driven by CastSession in Node.js, dials
// kastio-test-source over a real WebSocket and receives fMP4 for MSE.
// Run by `cargo xtask webos` after the module is built:
//   node --test bindings/web/test/e2e.test.mjs

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import assert from "node:assert/strict";

import { CastSession, loadCore, parseConnectUri } from "../src/index.ts";

const root = new URL("../../../", import.meta.url).pathname;
const sourceBin = process.env.KASTIO_TEST_SOURCE ?? join(root, "target/release/kastio-test-source");
const caps = {
  video: [{ codec: "h264", profile: "high", maxWidth: 1920, maxHeight: 1080, maxFps: 60 }],
  audio: [{ codec: "aac-lc", rates: [48000], channels: 2 }],
};

function startSource() {
  const child = spawn(sourceBin, ["--port", "0", "--host", "127.0.0.1"], { stdio: ["ignore", "pipe", "inherit"] });
  return new Promise((resolve, reject) => {
    child.stdout.once("data", (line) => resolve({ child, params: JSON.parse(String(line)) }));
    child.once("error", reject);
  });
}

test("connect URI parsing follows the spec", () => {
  const t = parseConnectUri("cast://192.168.0.20:47001?b=ws&s=00112233445566778899aabbccddeeff");
  assert.deepEqual(t, { host: "192.168.0.20", port: 47001, sessionId: "00112233445566778899aabbccddeeff" });
});

test("connect URI parsing rejects other bindings", () => {
  assert.throws(() => parseConnectUri("cast://h:1?b=wt&s=00112233445566778899aabbccddeeff"));
});

test("the sink receives playable fMP4 from a real source", async () => {
  await loadCore(readFileSync(join(root, "bindings/web/pkg/kastio_wasm_bg.wasm")));
  const { child, params } = await startSource();
  const video = [];
  const audio = [];
  let mimes = null;
  const closed = new Promise((resolve) => {
    const session = new CastSession(params, { name: "node test", capabilities: caps }, {
      onSelect: (tracks) => tracks.some((t) => t.kind === "video"),
      onTracks: (v, a) => { mimes = { v, a }; },
      onVideo: (s) => video.push(s),
      onAudio: (s) => audio.push(s),
      onClosed: resolve,
    });
    session.start();
    setTimeout(() => session.close(), 3000);
  });
  const event = await closed;
  child.kill();

  assert.equal(event.reason, "local");
  assert.match(mimes.v, /^video\/mp4; codecs="avc1\.64/);
  assert.equal(mimes.a, 'audio/mp4; codecs="mp4a.40.2"');
  // 3 s at 30 fps, with slack for start-up.
  assert.ok(video.length > 60, `only ${video.length} video segments`);
  assert.ok(audio.length > 100, `only ${audio.length} audio segments`);

  const dir = mkdtempSync(join(tmpdir(), "kastio-web-"));
  const files = { video: join(dir, "video.mp4"), audio: join(dir, "audio.mp4") };
  writeFileSync(files.video, Buffer.concat(video));
  writeFileSync(files.audio, Buffer.concat(audio));
  if (spawnSync("ffmpeg", ["-version"]).status === 0) {
    for (const file of Object.values(files)) {
      const run = spawnSync("ffmpeg", ["-v", "error", "-xerror", "-i", file, "-f", "null", "-"]);
      assert.equal(run.status, 0, `ffmpeg could not decode ${file}: ${run.stderr}`);
    }
  }
});
