import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtempSync, rmSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { addonName, addonMarker, verifyAddon } from "./addon.ts";

test("select only supported addon targets", () => {
  assert.equal(addonName("darwin", "arm64"), "gpui-native.darwin-arm64.node");
  assert.equal(addonName("linux", "x64"), "gpui-native.linux-x64-gnu.node");
  assert.throws(() => addonName("linux", "arm64"), /Unsupported/);
  assert.throws(() => addonName("darwin", "x64"), /Unsupported/);
});

test("reuse only matching addon bytes, target and revision", (context) => {
  const directory = mkdtempSync(join(tmpdir(), "wu-addon-"));
  context.after(() => rmSync(directory, { recursive: true }));
  const core = join(directory, "packages/core");
  mkdirSync(core, { recursive: true });
  const mac = addonName("darwin", "arm64");
  const linux = addonName("linux", "x64");
  for (const name of [mac, linux]) writeFileSync(join(core, name), "binary");
  const marker = join(directory, "revision");
  const expected = addonMarker(directory, mac);
  assert.throws(() => verifyAddon(directory, mac), /ENOENT/);
  writeFileSync(marker, expected);
  assert.equal(verifyAddon(directory, mac), join(core, mac));
  assert.throws(() => verifyAddon(directory, linux), /mismatch/);
  writeFileSync(marker, "old:" + expected);
  assert.throws(() => verifyAddon(directory, mac), /mismatch/);
  writeFileSync(marker, expected);
  writeFileSync(join(core, mac), "changed");
  assert.throws(() => verifyAddon(directory, mac), /mismatch/);
});
