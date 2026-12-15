import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { gpuiNative, packageManager } from "./package.json";

if (`bun@${Bun.version}` !== packageManager) throw new Error(`Use ${packageManager}`);
if (process.platform !== "linux" || process.arch !== "x64") throw new Error("Linux x64 pilot only");
if (existsSync(".upstream")) throw new Error("Already provisioned");

const staging = mkdtempSync(".provision-");
const run = (command: string, ...args: string[]) =>
  execFileSync(command, args, { cwd: staging, stdio: "inherit" });

try {
  run("git", "init", "--quiet");
  run("git", "fetch", "--depth=1", gpuiNative.repository, gpuiNative.revision);
  run("git", "checkout", "--detach", gpuiNative.revision);
  const manifest = readFileSync(join(staging, "crates/gpui-core/Cargo.toml"), "utf8");
  if (!manifest.includes(`rev = "${gpuiNative.gpuiRevision}"`)) throw new Error("GPUI revision mismatch");
  appendFileSync(
    join(staging, "crates/gpui-core/src/custom_elements/mod.rs"),
    "\n" + readFileSync(new URL("./about_registry.rs", import.meta.url), "utf8"),
  );
  run(process.execPath, "install", "--frozen-lockfile");
  run(process.execPath, "--filter", "@gpui-native/runtime", "build");
  run(process.execPath, "--filter", "@gpui-native/react", "build");
  run(process.execPath, "--filter", "@gpui-native/core", "build:release");
  const addon = readFileSync(join(staging, "packages/core/gpui-native.linux-x64-gnu.node"));
  const digest = createHash("sha256").update(addon).digest("hex");
  writeFileSync(join(staging, "revision"), `${gpuiNative.revision}:${digest}`);
  renameSync(staging, ".upstream");
} finally {
  rmSync(staging, { recursive: true, force: true });
}
