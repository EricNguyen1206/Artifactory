import { loadAddon } from "./addon";
import { encodeFrame, readRequest } from "./channel";

export async function startShell(): Promise<void> {
  const mode = process.argv[2];
  const interactive = mode === "--about" || mode === "--about-dev";
  for await (const request of readRequest(process.stdin, interactive)) {
    const { message } = request;
    if (message.kind !== "hello" && message.kind !== "mutation") throw new Error("Invalid request");
    if (interactive !== (message.kind === "mutation")) throw new Error("Unexpected About mode");

    const verifiedAddon = loadAddon();
    if (message.kind === "mutation") {
      const { openAbout } = await import("./About");
      openAbout(message.payload, mode === "--about-dev", verifiedAddon);
    }
    await Bun.write(Bun.stdout, encodeFrame({
      ...request,
      message: { kind: "ack", payload: { for_message: message.kind } },
    }));
  }
}

if (import.meta.main) {
  try {
    await startShell();
  } catch (error) {
    console.error(error);
    process.exit(1);
  }
}
