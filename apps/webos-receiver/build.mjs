// SPDX-License-Identifier: GPL-3.0-or-later

// Bundles the receiver into one classic script for Chromium 85 (webOS 22 has
// 87, Tizen 6.5 has 85) and copies the static files next to it. webOS loads
// apps from file://, where ES module scripts are blocked, so the output is an
// IIFE with the WebAssembly inlined.

import { build } from "esbuild";
import { cpSync, mkdirSync, rmSync } from "node:fs";

const out = "build";
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
cpSync("static", out, { recursive: true });

await build({
  entryPoints: ["src/main.ts"],
  bundle: true,
  format: "iife",
  target: "chrome85",
  outfile: `${out}/main.js`,
  loader: { ".wasm": "binary" },
  // The glue's URL-based loader is never called; the module comes in as bytes.
  define: { "import.meta.url": '""' },
  legalComments: "none",
  logLevel: "info",
});
