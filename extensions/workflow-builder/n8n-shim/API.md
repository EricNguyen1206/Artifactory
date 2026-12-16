# Wu n8n shim API

`index.ts` is written independently from the public n8n documentation for community
nodes. No n8n source (`n8n-workflow`, `n8n-nodes-base`) is copied or vendored. It runs
only in the Docker sandbox of `crates/workflow_runtime/src/bun.rs`: no network, read-only
root filesystem, no environment, no secrets.

A node file is loaded as CommonJS by the shim itself. `require("n8n-workflow")` returns
the surface below. Relative files and `node_modules` inside the installed package load;
every other module (`fs`, `net`, `child_process`, any `node:` builtin, other bare
names) throws `capability module <name> is not supported by the Wu n8n shim`.

Any property read on `this` or `this.helpers` that is not listed here throws
`capability <name> is not supported by the Wu n8n shim`. `fetch`, `WebSocket`,
`XMLHttpRequest`, `EventSource`, `Worker` and `Bun` are replaced by throwing stubs, the
environment is cleared, and `console.*` is forwarded as capped host logs.

## Shimmed APIs

| API | Behavior |
| --- | --- |
| `this.getInputData()` | Items of the single `main` input. Another index throws `multiple inputs`. |
| `this.getNodeParameter(name, itemIndex, fallback?)` | Dotted-path read of the node parameters. A value starting with `=` (an expression) throws `expression parameters`. A missing value without a fallback throws `NodeOperationError`. |
| `this.getCredentials(type)` | Returns `{reference: "cred:<type>"}` only, never a secret. The type must be declared by the package. |
| `this.getNode()` | `{id, name, type, typeVersion, parameters}`. |
| `this.helpers.httpRequest(options)` | `method`, `url`, `qs`, `headers`, `body` (object is sent as JSON), `json`, `returnFullResponse`, `ignoreHttpStatusErrors`, and `credential` (the reference from `getCredentials`). The call goes to the host broker, which checks the profile allowlist, injects the secret and returns text. A non-2xx status throws `NodeApiError` without the response body. |
| `this.helpers.returnJsonArray(data)` | Wraps an object or array into `[{json}]`. |
| `this.helpers.constructExecutionMetaData(items, {itemData})` | Adds `pairedItem`. |
| `this.helpers.prepareBinaryData` | Always throws `capability binary data ...`. |
| `INodeExecutionData` | `{json, pairedItem?}`. An item with `binary` is rejected. |
| `NodeOperationError(node, message, options?)` | Error class. |
| `NodeApiError(node, response, {message?, httpCode?})` | Error class; the response body is not copied. |
| `NodeConnectionType.Main` | The constant `"main"`. |

## Package credentials

`n8n.credentials` in `package.json` must list declarative Wu objects, not paths:
`{"name": "myApi", "inject": {"type": "bearer"}}`, where `type` is `header` or `query`
(with `"name"` for the header or parameter), `bearer` or `basic`. JavaScript credential
classes (path strings) and any other injection kind such as OAuth2 are rejected at install
time because the host never evaluates package code.

## Code node

`n8n-nodes-base.code` runs `jsCode` in the same sandbox with `items`, `$input.all()`,
`$input.first()`, `$input.last()`, `$json`, `$node`, `$item` and `$itemIndex`. Modes
`runOnceForAllItems` (default) and `runOnceForEachItem` are supported. Python is rejected
with `Python code nodes are not supported`.

## Limits

- One input and one-to-many outputs; no sub-nodes, no AI connections, no `this.continueOnFail`.
- Responses cross the bridge as text; a non-UTF-8 body is an error.
- Bridge bounds are enforced by the host: message size, message count, request count, total output and run time.
- Declarative (routing-only) nodes are rejected with `capability declarative nodes`.
- Runtime lockdown of globals is best effort only: node code can still reach runtime features the shim cannot intercept (for example dynamic `import()`). The Docker container (no network, read-only root, no environment, no secrets) is the security boundary, not the shim.
- A Code node can emit brokered HTTP requests through the bridge. They are bounded by the profile allowlist, request-count and size limits, and never carry secrets.

## Smoke check

`bun index.ts` is the container entry. `bun smoke.ts` (or
`node --experimental-strip-types smoke.ts`) runs the shim against a fixture node and a fake
bridge.
