// SPDX-License-Identifier: GPL-3.0-or-later

// Foundations hello world: load the protocol core from WebAssembly and report
// what this TV's browser engine supports. The real receiver replaces this.

import { loadCore } from "../../../bindings/web/src/index";
import wasm from "../../../bindings/web/pkg/kastio_wasm_bg.wasm";

interface Line {
  readonly label: string;
  readonly value: string;
  readonly ok: boolean;
}

function probeMse(type: string): boolean {
  return typeof MediaSource !== "undefined" && MediaSource.isTypeSupported(type);
}

async function run(): Promise<Line[]> {
  const lines: Line[] = [];
  const started = performance.now();
  try {
    const core = await loadCore(wasm);
    const ms = (performance.now() - started).toFixed(1);
    lines.push({ label: "WebAssembly core", value: `loaded in ${ms} ms`, ok: true });
    lines.push({ label: "Protocol version", value: core.protocolVersion, ok: true });
  } catch (e) {
    lines.push({ label: "WebAssembly core", value: `failed: ${String(e)}`, ok: false });
  }
  const h264 = probeMse('video/mp4; codecs="avc1.640028"');
  const aac = probeMse('audio/mp4; codecs="mp4a.40.2"');
  lines.push({ label: "MSE H.264 High 4.0", value: h264 ? "yes" : "no", ok: h264 });
  lines.push({ label: "MSE AAC-LC", value: aac ? "yes" : "no", ok: aac });
  lines.push({
    label: "WebCodecs",
    value: "VideoDecoder" in window ? "yes" : "no (expected before webOS 24)",
    ok: true,
  });
  lines.push({ label: "User agent", value: navigator.userAgent, ok: true });
  return lines;
}

function render(lines: Line[]): void {
  const list = document.getElementById("results");
  if (!list) return;
  for (const line of lines) {
    const row = document.createElement("li");
    row.className = line.ok ? "ok" : "fail";
    row.textContent = `${line.label}: ${line.value}`;
    list.appendChild(row);
  }
  const allOk = lines.every((l) => l.ok);
  const status = document.getElementById("status");
  if (status) status.textContent = allOk ? "All checks passed" : "Some checks failed";
}

run().then(render, (e: unknown) => {
  const status = document.getElementById("status");
  if (status) status.textContent = `Unexpected error: ${String(e)}`;
});
