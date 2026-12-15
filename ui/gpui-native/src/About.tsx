import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type React from "react";
import { Column, Image, Row, Text } from "../.upstream/packages/react/dist/components.js";
import { Button } from "../.upstream/packages/react/dist/kit.js";
import { createWindow, type GpuiWindowRoot } from "../.upstream/packages/react/dist/runtime.js";
import { listenForRuntimeErrors } from "../.upstream/packages/runtime/dist/runtime-errors.js";
import type { AboutView } from "./channel";

let root: GpuiWindowRoot;
let closing = false;

function close(copy: boolean) {
  if (closing) return;
  closing = true;
  root.close();
  process.exit(copy ? 21 : 20);
}

export function About(props: AboutView & { iconPath: string }): React.JSX.Element {
  return (
    <Column style={{ width: "100%", height: "100%", alignItems: "center", padding: 20,
      gap: 8, backgroundColor: "#1e222a", color: "#e5e9ef" }}>
      <Image src={props.iconPath} objectFit="contain" style={{ width: 64, height: 64 }} />
      <Text style={{ fontSize: 22 }}>{props.headline}</Text>
      {props.commit && <Text style={{ fontSize: 13, color: "#a9b5c6" }}>Commit</Text>}
      {props.commit && <Text style={{ fontSize: 13 }}>{props.commit}</Text>}
      <Text style={{ fontSize: 13, color: "#a9b5c6" }}>Version</Text>
      <Text>{props.version}</Text>
      <Row style={{ gap: 6, width: "100%" }}>
        <Button label="OK" outline autoFocus tabIndex={0} style={{ flexGrow: 1 }} onClick={() => close(false)} />
        <Button label="Copy" variant="primary" tabIndex={1} style={{ flexGrow: 1 }} onClick={() => close(true)} />
      </Row>
    </Column>
  );
}

export function openAbout(view: AboutView, dev: boolean) {
  const registry = readFileSync(new URL("../.upstream/crates/gpui-core/src/custom_elements/mod.rs", import.meta.url), "utf8");
  if (!/^\s*crate::kit::elements::register\(&mut registry\);$/m.test(registry) || typeof Button !== "function") {
    throw new Error("Kit controls unavailable");
  }
  const iconPath = fileURLToPath(new URL(
    `../../../crates/wu/resources/app-icon${dev ? "-dev" : ""}.png`, import.meta.url,
  ));
  readFileSync(iconPath);
  let copyFocused = false;
  let focus: (copy: boolean) => void;
  root = createWindow(<About {...view} iconPath={iconPath} />, {
    title: "About Wu", width: 440, height: 320, resizable: false,
    onEvent(event) {
      if (event.eventType === "windowClose") close(false);
    },
    onKeyDown(event) {
      if (event.isHeld) return;
      if (event.key === "escape") close(false);
      if (event.key === "tab") {
        copyFocused = !copyFocused;
        focus(copyFocused);
      }
      if (event.key === "enter") close(copyFocused);
    },
  });
  root.host.flush();
  const native = root.host.nativeRenderer;
  const column = root.host.root.firstChild;
  const row = column?.kind === "element" ? column.lastChild : null;
  const ok = row?.kind === "element" ? row.firstChild : null;
  const copy = row?.kind === "element" ? row.lastChild : null;
  if (!native.isInitialized?.() || !native.supportsWindowEvents?.() || !native.focusElement ||
      ok?.kind !== "element" || copy?.kind !== "element" ||
      ok.tag !== "kit-button" || copy.tag !== "kit-button" ||
      native.getCustomProp?.(ok.id, "label") !== '"OK"' ||
      native.getCustomProp?.(copy.id, "label") !== '"Copy"') {
    throw new Error("About controls failed to mount");
  }
  listenForRuntimeErrors(native, () => process.exit(1));
  focus = (selected) => native.focusElement?.(selected ? copy.id : ok.id);
  focus(false);
}
