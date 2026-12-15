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
  const mode = process.argv[2];
  const interactive = mode === "--about" || mode === "--about-dev";
  if (hello.message.kind !== (interactive ? "mutation" : "hello")) {
    throw new Error("Expected About request");
  }

  const addon = "../.upstream/packages/core/gpui-native.linux-x64-gnu.node";
  const bytes = readFileSync(new URL(addon, import.meta.url));
  const digest = createHash("sha256").update(bytes).digest("hex");
  const marker = readFileSync(new URL("../.upstream/revision", import.meta.url), "utf8");
  if (marker !== `${gpuiNative.revision}:${digest}`) throw new Error("Addon mismatch");
  const verifiedAddon: unknown = require(addon);

  if (hello.message.kind === "mutation") {
    const { openAbout } = await import("./About");
    openAbout(hello.message.payload, mode === "--about-dev", verifiedAddon);
    await Bun.write(Bun.stdout, encodeFrame({
      ...hello,
      message: { kind: "ack", payload: { for_message: "mutation" } },
    }));
    return;
  }

  const response = encodeFrame({
    ...hello,
    message: { kind: "ack", payload: { for_message: "hello" } },
  });
  await Bun.write(Bun.stdout, response);
}

if (import.meta.main) await startShell();
