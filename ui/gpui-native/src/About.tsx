import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type React from "react";
import { Column, Image, Row, Text } from "@gpui-native/react/components";
import { Button } from "@gpui-native/react/kit";
import { createWindow, type GpuiWindowRoot } from "@gpui-native/react/runtime";
import { loadNativeModule } from "@gpui-native/runtime/native-addon";
import { listenForRuntimeErrors } from "@gpui-native/runtime/runtime-errors";
import type { AboutView } from "./channel";

export function About(props: AboutView & { iconPath: string; close(copy: boolean): void }): React.JSX.Element {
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
        <Button label="OK" outline autoFocus tabIndex={0} style={{ flexGrow: 1 }} onClick={() => props.close(false)} />
        <Button label="Copy" variant="primary" tabIndex={1} style={{ flexGrow: 1 }} onClick={() => props.close(true)} />
      </Row>
    </Column>
  );
}

export function openAbout(view: AboutView, dev: boolean, verifiedAddon: unknown, standalone = false) {
  const addon = loadNativeModule();
  if (addon !== verifiedAddon || !("wuHasAboutButton" in addon) ||
      typeof addon.wuHasAboutButton !== "function" || addon.wuHasAboutButton() !== true ||
      typeof Button !== "function") {
    throw new Error("Kit controls unavailable");
  }
  const iconPath = fileURLToPath(new URL(
    `../../../crates/wu/resources/app-icon${dev ? "-dev" : ""}.png`, import.meta.url,
  ));
  readFileSync(iconPath);
  let closing = false;
  function close(copy: boolean) {
    if (closing) return;
    closing = true;
    root.close();
    if (standalone) {
      if (copy) console.log("Copy requested in preview");
      process.exit(0);
    }
    process.exit(copy ? 21 : 20);
  }
  let copyFocused = false;
  let focus: (copy: boolean) => void;
  const props = { ...view, iconPath, close };
  const root: GpuiWindowRoot = createWindow(<About {...props} />, {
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
  const native = root.host.nativeRenderer;
  function bindControls() {
    root.host.flush();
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
    focus = (selected) => native.focusElement?.(selected ? copy.id : ok.id);
    focus(copyFocused);
  }
  bindControls();
  listenForRuntimeErrors(native, () => process.exit(1));

  let Current = About;
  return (Next: typeof About) => {
    try {
      root.render(<Next {...props} />);
      bindControls();
      Current = Next;
    } catch (error) {
      try {
        root.render(<Current {...props} />);
        bindControls();
      } catch (restoreError) {
        console.error("Cannot restore About", restoreError);
        process.exit(1);
      }
      throw error;
    }
  };
}
