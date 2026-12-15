import assert from "node:assert/strict";
import { test } from "node:test";
import { createFeatureMount, mount } from "./features.ts";

test("unregistered features have no worker mount", () => {
  assert.throws(() => mount("about", 0), /unregistered feature/);
  assert.throws(() => mount("settings_ui", 0), /unregistered feature/);
});

test("unmount fences queued callbacks and aborts subscriptions once", () => {
  const mountCallbacks = [];
  const observed = [];
  const mountFixture = createFeatureMount(new Map([
    ["fixture", ({ guard, signal }) => {
      const callback = guard((event) => observed.push(event));
      mountCallbacks.push(() => callback("event"));
      signal.addEventListener("abort", () => {
        observed.push("cleanup");
        callback("during cleanup");
      }, { once: true });
    }],
  ]));

  const unmount = mountFixture("fixture", 1);
  mountCallbacks.at(0)?.();
  unmount();
  unmount();
  mountCallbacks.at(0)?.();
  assert.deepEqual(observed, ["event", "cleanup"]);
});

test("replacement fences prior lifetimes and rejects older generations", () => {
  const callbacks = [];
  const observed = [];
  const mountFixture = createFeatureMount(new Map([
    ["fixture", ({ generation, guard }) => {
      callbacks.push(guard(() => observed.push(generation)));
    }],
  ]));

  const first = mountFixture("fixture", 1);
  const second = mountFixture("fixture", 2);
  const remount = mountFixture("fixture", 2);
  first();
  second();
  callbacks.forEach((callback) => callback());
  assert.deepEqual(observed, [2]);
  remount();
  assert.throws(() => mountFixture("fixture", 1), /stale generation/);
  assert.throws(() => mountFixture("fixture", NaN), /invalid generation/);
});

test("mounts are scoped per ID and failed setup fences its callbacks", () => {
  const callbacks = [];
  const observed = [];
  const mountFixture = createFeatureMount(new Map([
    ["first", ({ guard }) => {
      callbacks.push(guard(() => observed.push("first")));
    }],
    ["second", ({ guard }) => {
      callbacks.push(guard(() => observed.push("second")));
      throw new Error("setup failed");
    }],
  ]));

  const unmount = mountFixture("first", 3);
  assert.throws(() => mountFixture("second", 1), /setup failed/);
  callbacks.forEach((callback) => callback());
  assert.deepEqual(observed, ["first"]);
  unmount();
});
