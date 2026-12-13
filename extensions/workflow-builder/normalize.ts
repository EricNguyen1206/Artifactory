import { readFileSync } from "node:fs";

// Some Docker hosts accept resource flags even when their cgroup controllers are unavailable.
const memory = Number(readFileSync("/sys/fs/cgroup/memory.max", "utf8"));
const [quota, period] = readFileSync("/sys/fs/cgroup/cpu.max", "utf8")
  .trim().split(/\s+/).map(Number);
if (!(memory > 0 && memory <= 256 * 1024 * 1024 && quota > 0 && quota <= period)) {
  process.exit(1);
}

const request: unknown = await Bun.file("/input/request.json").json();
if (
  !request || typeof request !== "object" ||
  Object.keys(request).length !== 1 || !("text" in request) ||
  typeof request.text !== "string"
) {
  process.exit(1);
}

const text = request.text.trim().replace(/\s+/gu, " ");
await Bun.write("/output/response.json", JSON.stringify({ text }));
await Bun.write(Bun.stdout, Bun.file("/output/response.json"));
