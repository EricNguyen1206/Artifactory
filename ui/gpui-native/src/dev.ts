import { watch } from "node:fs";
import { createRequire } from "node:module";
import type { About } from "./About";

const requireModule = createRequire(import.meta.url);

export function reloadAbout(path: string, render: (component: typeof About) => void) {
  // Keep the window, React runtime and native addon in the module cache.
  delete requireModule.cache[requireModule.resolve(path)];
  const { About } = requireModule(path);
  if (typeof About !== "function") throw new Error("Missing About component");
  render(About);
}

if (import.meta.main) {
  const { loadAddon } = await import("./addon");
  const addon = loadAddon();
  const path = requireModule.resolve("./About.tsx");
  const { openAbout }: typeof import("./About") = requireModule(path);
  const render = openAbout({
    headline: "Wu Dev 1.7.0 (debug)", version: "1.7.0", commit: "15de3701", iconId: "wu",
  }, true, addon, true);

  let pending: ReturnType<typeof setTimeout> | undefined;
  watch(new URL(".", import.meta.url), (_, file) => {
    if (file !== "About.tsx") return;
    clearTimeout(pending);
    pending = setTimeout(() => {
      try {
        reloadAbout(path, render);
      } catch (error) {
        console.error("About reload failed", error);
      }
    }, 40);
  });
}
