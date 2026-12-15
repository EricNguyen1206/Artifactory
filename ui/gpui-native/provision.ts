import { execFileSync } from "node:child_process";
import { addonMarker, addonName, checkRuntime, upstream, verifyAddon } from "./src/addon";
import { appendFileSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { gpuiNative } from "./package.json";

checkRuntime();
const name = addonName();
if (existsSync(upstream)) {
  console.log("Reusing", verifyAddon(upstream, name));
  process.exit(0);
}

const staging = mkdtempSync(".provision-");
const env = process.env.GITHUB_ACTIONS === "true"
  ? process.env
  : { ...process.env, CARGO_BUILD_JOBS: "1" };
const run = (command: string, ...args: string[]) =>
  execFileSync(command, args, { cwd: staging, stdio: "inherit", env });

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
  writeFileSync(join(staging, "revision"), addonMarker(staging, name));
  renameSync(staging, upstream);
} finally {
  rmSync(staging, { recursive: true, force: true });
}
