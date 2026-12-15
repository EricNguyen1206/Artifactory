import { readFileSync, readSync, writeSync } from "node:fs";
import { createElement } from "react";
import { createGpuiRenderer } from "@gpui-native/react/renderer";
import { MemoryNativeRenderer } from "@gpui-native/runtime/native";
import { gpuiNative, packageManager } from "../package.json";
import { decode, encodeFrame, readFrameLength, VERSION, type AboutView, type Envelope } from "./channel";

function readBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  for (let offset = 0; offset < length;) {
    const count = readSync(0, bytes, offset, length - offset, null);
    if (!count) throw new Error("Incomplete worker input");
    offset += count;
  }
  return bytes;
}

function send(envelope: Envelope): void {
  const bytes = encodeFrame(envelope);
  for (let offset = 0; offset < bytes.length;) {
    const count = writeSync(1, bytes, offset, bytes.length - offset);
    if (!count) throw new Error("Worker output closed");
    offset += count;
  }
}

function render(view: AboutView): AboutView {
  const memory = new MemoryNativeRenderer();
  const host = createGpuiRenderer(memory);
  try {
    const fields = [view.iconId, view.headline, view.version];
    if (view.commit !== undefined) fields.push(view.commit);
    host.render(createElement("div", null,
      ...fields.map((text, key) => createElement("div", { key }, text))));
    host.flush();
    const root = memory.nodes.get(host.root.id);
    const container = root?.children.length === 1 && memory.nodes.get(root.children[0]);
    if (!container || container.children.length !== fields.length) throw new Error("Invalid About tree");
    const [iconId, headline, version, commit] = container.children.map((id) => {
      const field = memory.nodes.get(id);
      const leaf = field?.children.length === 1 && memory.nodes.get(field.children[0]);
      if (!leaf || leaf.type !== "text" || typeof leaf.text !== "string") throw new Error("Invalid About field");
      return leaf.text;
    });
    if (iconId !== "wu") throw new Error("Unknown icon");
    return { iconId, headline, version, ...(commit === undefined ? {} : { commit }) };
  } finally {
    host.destroy();
  }
}

export async function startWorker(): Promise<void> {
  if (`bun@${Bun.version}` !== packageManager) throw new Error("Unexpected Bun version");
  if (readFileSync(".upstream/revision", "utf8") !== gpuiNative.revision) throw new Error("Unexpected GPUI Native revision");
  const [workspace, generation, revision] = process.argv.slice(2).map(Number);
  const scope = { version: VERSION, workspace, generation, revision } as const;
  send({ ...scope, message: { kind: "hello", payload: { feature: "about" } } });
  const command = decode(readBytes(readFrameLength(readBytes(4))));
  if (command.workspace !== workspace || command.generation !== generation ||
      command.revision !== revision || command.message.kind !== "command") {
    throw new Error("Invalid worker command");
  }
  send({ ...scope, message: { kind: "mutation", payload: render(command.message.payload) } });
}

if (import.meta.main) await startWorker();
