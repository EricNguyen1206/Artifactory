import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createElement } from "react";
import { loadAddon } from "./addon";
import { decodeFrame, encodeFrame } from "./channel";

const memoryOnly = process.argv[2] === "--memory-only";
const verified = memoryOnly ? undefined : loadAddon();
const { mountGpui } = await import("@gpui-native/react/testing");
const { About } = await import("./About");
const clicks: boolean[] = [];
const view = {
  iconId: "wu", iconPath: "icon.png", headline: "Wu test", version: "1.0",
  close: (copy: boolean) => clicks.push(copy),
} as const;
const root = mountGpui(createElement(About, { ...view, commit: "15de3701" }));
try {
  root.findByText(view.headline);
  root.findByText(view.version);
  root.findByText("15de3701");
  const buttons = root.findAll((element) => element.tag === "kit-button");
  assert.deepEqual(buttons.map((button) => button.prop("label")), ["OK", "Copy"]);
  for (const button of buttons) button.click();
  assert.deepEqual(clicks, [false, true]);
  root.render(createElement(About, view));
  root.host.flush();
  assert.equal(root.findAll((element) => element.text.includes("Commit") ||
    element.text.includes("15de3701")).length, 0);
  root.findByText(view.version);
} finally {
  root.unmount();
}
console.log("About memory renderer passed");
if (memoryOnly) process.exit(0);

const { loadNativeModule } = await import("@gpui-native/runtime/native-addon");
const addon = loadNativeModule();
assert.equal(addon, verified);
assert.ok("wuHasAboutButton" in addon && typeof addon.wuHasAboutButton === "function");
assert.equal(addon.wuHasAboutButton(), true);

const scope = { version: 1, workspace: 1, generation: 1, revision: 1 } as const;
const response = execFileSync(process.execPath, ["--no-env-file", "--no-install", "src/shell.tsx"], {
  input: encodeFrame({ ...scope, message: { kind: "hello", payload: { feature: "about" } } }),
  timeout: 2000,
});
assert.deepEqual(decodeFrame(response), {
  ...scope,
  message: { kind: "ack", payload: { for_message: "hello" } },
});
