import { createHash } from "node:crypto";
import { closeSync, existsSync, openSync, readFileSync, readSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import manifest from "../package.json" with { type: "json" };

export const upstream = fileURLToPath(new URL("../.upstream", import.meta.url));

export function addonName(platform = process.platform, arch = process.arch): string {
  if (platform === "darwin" && arch === "arm64") return "gpui-native.darwin-arm64.node";
  if (platform === "linux" && arch === "x64") return "gpui-native.linux-x64-gnu.node";
  throw new Error(`Unsupported GPUI Native target: ${platform}-${arch}`);
}

export function checkRuntime() {
  if (`bun@${Bun.version}` !== manifest.packageManager) {
    throw new Error(`Use ${manifest.packageManager}`);
  }
}

export function addonMarker(directory: string, name: string): string {
  const { revision, gpuiRevision } = manifest.gpuiNative;
  const digest = createHash("sha256");
  digest.update(readFileSync(new URL("../about_registry.rs", import.meta.url)));
  const buffer = Buffer.allocUnsafe(256 * 1024);
  const file = openSync(join(directory, "packages/core", name), "r");
  try {
    for (;;) {
      const count = readSync(file, buffer, 0, buffer.length, null);
      if (!count) break;
      digest.update(buffer.subarray(0, count));
    }
  } finally {
    closeSync(file);
  }
  return [revision, gpuiRevision, name, digest.digest("hex")].join(":");
}

export function verifyAddon(directory = upstream, name = addonName()): string {
  const marker = readFileSync(join(directory, "revision"), "utf8");
  if (marker !== addonMarker(directory, name)) {
    throw new Error("Addon mismatch. Preserve the existing .upstream and provision separately.");
  }
  return join(directory, "packages/core", name);
}

export function loadAddon(): unknown {
  checkRuntime();
  if (!existsSync(upstream)) {
    throw new Error(`Missing ${addonName()}. Extract the matching Wu CI addon.tar.gz in ui/gpui-native.`);
  }
  const path = verifyAddon();
  process.env.GPUI_NATIVE_LIBRARY_PATH = path;
  return require(path);
}
