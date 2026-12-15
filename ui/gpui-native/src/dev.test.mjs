import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { reloadAbout } from "./dev.ts";

test("bad edits leave the last view active and the next save can recover", (context) => {
  const directory = mkdtempSync(join(tmpdir(), "wu-reload-"));
  context.after(() => rmSync(directory, { recursive: true }));
  const source = join(directory, "About.cjs");
  const seen = [];
  const render = (component) => seen.push(component());
  writeFileSync(source, "exports.About = () => 1");
  reloadAbout(source, render);
  writeFileSync(source, "exports.About = ");
  assert.throws(() => reloadAbout(source, render), /Unexpected end of (input|file)/i);
  writeFileSync(source, "exports.About = null");
  assert.throws(() => reloadAbout(source, render), /Missing About/);
  writeFileSync(source, "exports.About = () => 2");
  reloadAbout(source, render);
  assert.deepEqual(seen, [1, 2]);
});

test("Bun reloads the edited TSX module in the same process", { skip: !process.versions.bun }, (context) => {
  const directory = mkdtempSync(join(tmpdir(), "wu-tsx-"));
  context.after(() => rmSync(directory, { recursive: true }));
  const source = join(directory, "About.tsx");
  const seen = [];
  for (const value of [1, 2]) {
    writeFileSync(source, `/** @jsxRuntime classic */
      const React = { createElement: (_tag: string, props: { value: number }) => props.value };
      export function About() { return <div value={${value}} />; }`);
    reloadAbout(source, (component) => seen.push(component()));
  }
  assert.deepEqual(seen, [1, 2]);
});
