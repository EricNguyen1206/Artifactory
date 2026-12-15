import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { gpuiNative, packageManager } from "../package.json";
import { decodeFrame, encodeFrame, MAX_FRAME_BYTES } from "./channel";

export async function startShell(): Promise<void> {
  if (`bun@${Bun.version}` !== packageManager) throw new Error(`Use ${packageManager}`);
  const chunks: Buffer[] = [];
  let length = 0;
  for await (const chunk of process.stdin) {
    length += chunk.length;
    if (length > MAX_FRAME_BYTES + 4) throw new Error("Oversized handshake");
    chunks.push(chunk);
  }
  const hello = decodeFrame(Buffer.concat(chunks));
  if (hello.message.kind !== "hello") throw new Error("Expected About handshake");

  const addon = "../.upstream/packages/core/gpui-native.linux-x64-gnu.node";
  const bytes = readFileSync(new URL(addon, import.meta.url));
  const digest = createHash("sha256").update(bytes).digest("hex");
  const marker = readFileSync(new URL("../.upstream/revision", import.meta.url), "utf8");
  if (marker !== `${gpuiNative.revision}:${digest}`) throw new Error("Addon mismatch");
  require(addon);

  const response = encodeFrame({
    ...hello,
    message: { kind: "ack", payload: { for_message: "hello" } },
  });
  await Bun.write(Bun.stdout, response);
}

if (import.meta.main) await startShell();
