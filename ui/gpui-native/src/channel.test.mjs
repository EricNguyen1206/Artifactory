import assert from "node:assert/strict";
import { test } from "node:test";
import { encodeFrame, readRequest } from "./channel.ts";

const request = {
  version: 1, workspace: 2, generation: 3, revision: 4,
  message: { kind: "mutation", payload: { headline: "Wu", version: "1", iconId: "wu" } },
};
const frame = encodeFrame(request);

test("interactive request mounts before EOF and disconnects on owner loss", async () => {
  const stream = readRequest([frame.slice(0, 2), frame.slice(2, 6), frame.slice(6)], true);
  assert.deepEqual((await stream.next()).value, request);
  await assert.rejects(stream.next(), /owner disconnected/);
});

test("reject repeated, truncated and oversized requests", async () => {
  const stream = readRequest([frame, frame], true);
  await stream.next();
  await assert.rejects(stream.next(), /Unexpected/);
  await assert.rejects(readRequest([frame.slice(0, -1)], true).next(), /Incomplete/);
  await assert.rejects(readRequest([Uint8Array.of(255, 255, 255, 255)], true).next(), /length/);
  await assert.rejects(readRequest([frame, frame], false).next(), /Unexpected/);
});

test("probe accepts one frame and exits", async () => {
  const stream = readRequest([frame], false);
  assert.deepEqual((await stream.next()).value, request);
  assert.equal((await stream.next()).done, true);
});
