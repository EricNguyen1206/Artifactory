// Runnable with `bun smoke.ts` or `node --experimental-strip-types smoke.ts`. Exercises the
// shim against a tiny fixture node and a fake host bridge; no Docker needed.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CapabilityError, runCode, runCommunityNode } from "./index.ts";

const root = mkdtempSync(join(tmpdir(), "shim-"));
mkdirSync(join(root, "dist"));
writeFileSync(
  join(root, "dist/Fixture.node.js"),
  `
const { NodeOperationError } = require("n8n-workflow");
class Fixture {
  async execute() {
    const items = this.getInputData();
    const mode = this.getNodeParameter("mode", 0, "echo");
    if (mode === "fs") { require("fs"); }
    if (mode === "binary") { await this.helpers.prepareBinaryData(Buffer.from("x")); }
    if (mode === "unknown") { this.helpers.writeFile; }
    if (mode === "fail") { throw new NodeOperationError(this.getNode(), "boom"); }
    const credential = await this.getCredentials("fixtureApi");
    const body = await this.helpers.httpRequest({ method: "POST", url: "https://api.example/x", body: { n: items.length }, credential });
    return [this.helpers.returnJsonArray({ reference: credential.reference, body })];
  }
}
module.exports = { Fixture };
`,
);

const node = { id: "n1", name: "Fixture", type: "pkg.fixture", typeVersion: 1 };
const make = (mode: string) => ({
  mode: "community" as const,
  entry: "dist/Fixture.node.js",
  packageRoot: root,
  node,
  parameters: { mode },
  items: [{ json: { a: 1 } }],
  credentials: ["fixtureApi"],
});
const calls: any[] = [];
const bridge = {
  send() {},
  async call(request: any) {
    calls.push(request);
    return { status: 200, headers: {}, body: JSON.stringify({ ok: true }) };
  },
};

const outputs = await runCommunityNode(make("echo"), bridge);
assert.deepEqual(outputs, [[{ json: { reference: "cred:fixtureApi", body: { ok: true } } }]]);
assert.equal(calls[0].credential, "cred:fixtureApi");
assert.equal(calls[0].verb, "POST");
assert.equal(calls[0].body, '{"n":1}');
assert.ok(!JSON.stringify(calls).includes("secret"));

await assert.rejects(runCommunityNode(make("fs"), bridge), (error: Error) => error instanceof CapabilityError && /module fs/.test(error.message));
await assert.rejects(runCommunityNode(make("binary"), bridge), /binary data/);
await assert.rejects(runCommunityNode(make("unknown"), bridge), /helpers.writeFile is not supported/);
await assert.rejects(runCommunityNode(make("fail"), bridge), /boom/);

const code = (parameters: Record<string, unknown>) => ({
  ...make("x"),
  mode: "code" as const,
  parameters,
  items: [{ json: { n: 1 } }, { json: { n: 2 } }],
});
assert.deepEqual(
  await runCode(code({ jsCode: "return $input.all().map((item) => ({ json: { n: item.json.n * 2, first: $json.n } }));" })),
  [[{ json: { n: 2, first: 1 } }, { json: { n: 4, first: 1 } }]],
);
assert.deepEqual(
  await runCode(code({ mode: "runOnceForEachItem", jsCode: "return { json: { n: $json.n + 10 } };" })),
  [[{ json: { n: 11 } }, { json: { n: 12 } }]],
);
await assert.rejects(runCode(code({ language: "python", pythonCode: "x" })), /^NodeOperationError: Python code nodes are not supported$/);
console.log("shim smoke ok");
