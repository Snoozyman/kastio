// SPDX-License-Identifier: GPL-3.0-or-later

import assert from "node:assert/strict";
import { test } from "node:test";
import { tizenPayload } from "../src/platform.ts";

const cast = { uri: "cast://192.168.0.5:47800/s", token: "abc" };

test("a remote-control launch's metaTag comes out of PAYLOAD.values", () => {
  const data = [{ key: "PAYLOAD", value: [JSON.stringify({ values: JSON.stringify(cast) })] }];
  assert.deepEqual(JSON.parse(tizenPayload(data) as string), cast);
});

test("parameters passed straight in PAYLOAD come out as they are", () => {
  assert.deepEqual(tizenPayload([{ key: "PAYLOAD", value: [JSON.stringify(cast)] }]), cast);
  assert.equal(tizenPayload([{ key: "PAYLOAD", value: ["not json"] }]), "not json");
});

test("a launch without PAYLOAD has no parameters", () => {
  assert.equal(tizenPayload(undefined), null);
  assert.equal(tizenPayload([]), null);
  assert.equal(tizenPayload([{ key: "other", value: ["x"] }]), null);
  assert.equal(tizenPayload([{ key: "PAYLOAD", value: [] }]), null);
});
