// SPDX-License-Identifier: GPL-3.0-or-later

// Packages the built receiver (build/) as a Samsung Tizen widget,
// ../../dist/Kastio-<version>-tizen.wgt. The package is unsigned: Samsung TVs
// install only packages signed for them, which Tizen Studio or an installer
// such as Apps2Samsung does, with the TV in Developer Mode.

import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const { version } = JSON.parse(readFileSync("package.json", "utf8"));
const staging = "build-tizen";
const out = resolve(`../../dist/Kastio-${version}-tizen.wgt`);

rmSync(staging, { recursive: true, force: true });
cpSync("build", staging, { recursive: true });
// The webOS manifest has no use on Tizen.
rmSync(`${staging}/appinfo.json`);
const config = readFileSync("tizen/config.xml", "utf8").replace("@VERSION@", version);
writeFileSync(`${staging}/config.xml`, config);

mkdirSync("../../dist", { recursive: true });
rmSync(out, { force: true });
execFileSync("zip", ["-q", "-r", "-X", out, "."], { cwd: staging, stdio: "inherit" });
console.log(`Built ${out} (unsigned)`);
