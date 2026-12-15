import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gpuiNative, packageManager } from "./package.json";

if (`bun@${Bun.version}` !== packageManager) throw new Error(`Use ${packageManager}`);
const staging = mkdtempSync(join(tmpdir(), "wu-gpui-"));
const git = (...args: string[]) =>
  execFileSync("git", args, { cwd: staging, stdio: "inherit" });

try {
  git("init", "--quiet");
  git("fetch", "--depth=1", gpuiNative.repository, gpuiNative.revision);
  git("checkout", gpuiNative.revision, "--", "packages/react/src", "packages/runtime/src", "LICENSE");
  mkdirSync(".upstream");
  for (const path of ["LICENSE", "packages"]) {
    cpSync(join(staging, path), join(".upstream", path), { recursive: true });
  }
  writeFileSync(".upstream/revision", gpuiNative.revision);
} finally {
  rmSync(staging, { recursive: true, force: true });
}
