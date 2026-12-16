// Wu n8n shim. Written from the public n8n documentation; it contains no n8n source.
// It runs only inside the Docker sandbox of crates/workflow_runtime/src/bun.rs: no network,
// read-only root, no secrets. Its protocol with the host is newline-delimited JSON:
//   stdout  {"request":{"method":"http",...}} | {"log":"..."} | {"result":{"outputs":[[{json}]]}} | {"error":{"message"}}
//   stdin   {"response":{"status","headers","body"} | {"error"}}
// See API.md for the supported surface. Anything not documented there throws a
// capability error.
import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, resolve as resolvePath, sep } from "node:path";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export interface INodeExecutionData {
  json: Record<string, Json>;
  pairedItem?: number | { item: number };
  binary?: unknown;
}

interface Request {
  mode: "community" | "code";
  entry?: string;
  packageRoot?: string;
  node: { id: string; name: string; type: string; typeVersion: number };
  parameters: Record<string, unknown>;
  items: INodeExecutionData[];
  credentials: string[];
}

export interface Bridge {
  send(message: unknown): void;
  call(request: Record<string, unknown>): Promise<any>;
}

const LOG_LIMIT = 1000;
const MESSAGE_LIMIT = 2000;

export class CapabilityError extends Error {
  constructor(capability: string) {
    super(`capability ${capability} is not supported by the Wu n8n shim`);
    this.name = "CapabilityError";
  }
}

export class NodeOperationError extends Error {
  node: unknown;
  description?: string;
  constructor(node: unknown, error: string | Error, options: { description?: string; itemIndex?: number } = {}) {
    super(typeof error === "string" ? error : error.message);
    this.name = "NodeOperationError";
    this.node = node;
    this.description = options.description;
  }
}

export class NodeApiError extends Error {
  node: unknown;
  httpCode?: string;
  constructor(node: unknown, errorResponse: Record<string, unknown>, options: { message?: string; httpCode?: string } = {}) {
    // The response body is never copied into the message: it can echo request secrets.
    super(options.message ?? `The service returned an error${options.httpCode ? ` (${options.httpCode})` : ""}`);
    this.name = "NodeApiError";
    this.node = node;
    this.httpCode = options.httpCode;
  }
}

export const NodeConnectionType = Object.freeze({ Main: "main" });

function strictObject<T extends object>(allowed: T, label: string): T {
  return new Proxy(allowed, {
    get(target, property, receiver) {
      if (typeof property === "symbol" || property === "then" || property === "toJSON" || property in target) {
        return Reflect.get(target, property, receiver);
      }
      throw new CapabilityError(`${label}.${property}`);
    },
  });
}

function plainObject(value: unknown): value is Record<string, Json> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function lookup(parameters: Record<string, unknown>, path: string): unknown {
  let current: unknown = parameters;
  for (const part of path.split(".")) {
    if (!plainObject(current) || !Object.hasOwn(current, part)) return undefined;
    current = (current as Record<string, unknown>)[part];
  }
  return current;
}

function normalizeItems(value: unknown, label: string): INodeExecutionData[] {
  if (!Array.isArray(value)) throw new NodeOperationError({}, `${label} must return an array of items`);
  return value.map((entry) => {
    if (plainObject(entry) && "binary" in entry && entry.binary !== undefined) {
      throw new CapabilityError("binary data");
    }
    if (plainObject(entry) && plainObject((entry as any).json)) {
      const result: INodeExecutionData = { json: (entry as any).json };
      const paired = (entry as any).pairedItem;
      if (typeof paired === "number" || (plainObject(paired) && typeof (paired as any).item === "number")) {
        result.pairedItem = paired as any;
      }
      return result;
    }
    if (plainObject(entry)) return { json: entry as Record<string, Json> };
    throw new NodeOperationError({}, `${label} returned an item that is not an object`);
  });
}

function queryString(query: unknown): string {
  if (!plainObject(query)) return "";
  const parameters = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) parameters.append(key, String(value));
  const text = parameters.toString();
  return text ? text : "";
}

function credentialToken(value: unknown): string | undefined {
  if (value === undefined || value === null) return undefined;
  if (typeof value === "string" && value.startsWith("cred:")) return value;
  if (plainObject(value) && typeof (value as any).reference === "string") return (value as any).reference;
  throw new NodeOperationError({}, "credential must be the reference returned by getCredentials");
}

export function createContext(request: Request, bridge: Bridge) {
  const allowedCredentials = new Set(request.credentials);
  let chain: Promise<unknown> = Promise.resolve();

  const httpRequest = async (options: Record<string, any>) => {
    if (typeof options?.url !== "string") throw new NodeOperationError(request.node, "url is required");
    const headers: Record<string, string> = {};
    for (const [name, value] of Object.entries(options.headers ?? {})) headers[name] = String(value);
    let body: string | undefined;
    if (options.body !== undefined && options.body !== null) {
      if (typeof options.body === "string") body = options.body;
      else {
        body = JSON.stringify(options.body);
        if (!Object.keys(headers).some((name) => name.toLowerCase() === "content-type")) {
          headers["content-type"] = "application/json";
        }
      }
    }
    const query = queryString(options.qs);
    let url = options.url as string;
    if (query) url += (url.includes("?") ? "&" : "?") + query;
    const credential = credentialToken(options.credential);
    if (credential !== undefined && !allowedCredentials.has(credential.slice("cred:".length))) {
      throw new NodeOperationError(request.node, "node did not declare this credential");
    }
    // One bridge call at a time: the host answers requests in order.
    const reply: any = await (chain = chain.then(() =>
      bridge.call({
        method: "http",
        verb: String(options.method ?? "GET").toUpperCase(),
        url,
        headers,
        body,
        credential,
      }),
    ));
    if (reply?.error !== undefined) throw new NodeOperationError(request.node, String(reply.error).slice(0, MESSAGE_LIMIT));
    const status: number = reply.status;
    if (status < 200 || status >= 300) {
      if (options.ignoreHttpStatusErrors) {
        return options.returnFullResponse ? { statusCode: status, headers: reply.headers, body: reply.body } : reply.body;
      }
      throw new NodeApiError(request.node, {}, { httpCode: String(status) });
    }
    let parsed: unknown = reply.body;
    if (options.json !== false && typeof reply.body === "string") {
      try {
        parsed = JSON.parse(reply.body);
      } catch {
        parsed = reply.body;
      }
    }
    return options.returnFullResponse ? { statusCode: status, headers: reply.headers, body: parsed } : parsed;
  };

  const helpers = strictObject(
    {
      httpRequest,
      returnJsonArray(data: unknown): INodeExecutionData[] {
        const values = Array.isArray(data) ? data : [data];
        return values.map((value) => ({ json: plainObject(value) && plainObject((value as any).json) ? (value as any).json : (value as any) }));
      },
      constructExecutionMetaData(inputData: INodeExecutionData[], options: { itemData: { item: number } | { item: number }[] }) {
        const source = Array.isArray(options.itemData) ? options.itemData[0] : options.itemData;
        return inputData.map((item) => ({ ...item, pairedItem: { item: source.item } }));
      },
      prepareBinaryData(): never {
        throw new CapabilityError("binary data");
      },
    },
    "helpers",
  );

  return strictObject(
    {
      getInputData: (inputIndex = 0) => {
        if (inputIndex !== 0) throw new CapabilityError("multiple inputs");
        return request.items;
      },
      getNodeParameter: (name: string, _itemIndex: number, fallback?: unknown) => {
        const value = lookup(request.parameters, name);
        if (typeof value === "string" && value.startsWith("=")) throw new CapabilityError("expression parameters");
        if (value !== undefined) return value;
        if (fallback !== undefined) return fallback;
        throw new NodeOperationError(request.node, `Could not get parameter ${name}`);
      },
      getCredentials: async (type: string) => {
        if (!allowedCredentials.has(type)) {
          throw new NodeOperationError(request.node, `Node does not declare credential ${type}`);
        }
        // The host injects the secret on the wire; the sandbox only ever holds this reference.
        return Object.freeze({ reference: `cred:${type}` });
      },
      getNode: () => ({ ...request.node, parameters: request.parameters }),
      helpers,
    },
    "this",
  );
}

function sanitizeMessage(error: unknown): string {
  const text = error instanceof Error ? error.message : String(error);
  return text.slice(0, MESSAGE_LIMIT);
}

function loadPackage(root: string, api: Record<string, unknown>) {
  const cache = new Map<string, { exports: any }>();
  const inside = (path: string) => path === root || path.startsWith(root + sep);
  const find = (base: string): string => {
    for (const candidate of [base, `${base}.js`, `${base}.json`, resolvePath(base, "index.js")]) {
      if (inside(candidate) && existsSync(candidate) && statSync(candidate).isFile()) return candidate;
    }
    throw new NodeOperationError({}, `Cannot find module ${base.slice(root.length)}`);
  };
  const load = (file: string): any => {
    const cached = cache.get(file);
    if (cached) return cached.exports;
    const module = { exports: {} as any };
    cache.set(file, module);
    const source = readFileSync(file, "utf8");
    if (file.endsWith(".json")) {
      module.exports = JSON.parse(source);
      return module.exports;
    }
    const factory = new Function("exports", "require", "module", "__filename", "__dirname", source);
    factory(module.exports, makeRequire(dirname(file)), module, file, dirname(file));
    return module.exports;
  };
  const makeRequire = (directory: string) => (specifier: string) => {
    if (specifier === "n8n-workflow") return api;
    if (specifier.startsWith("./") || specifier.startsWith("../")) {
      return load(find(resolvePath(directory, specifier)));
    }
    if (/^node:|^[a-z_]+$/.test(specifier) && !existsSync(resolvePath(root, "node_modules", specifier))) {
      throw new CapabilityError(`module ${specifier}`);
    }
    const modules = resolvePath(root, "node_modules", specifier);
    if (!specifier.startsWith("/") && !specifier.includes("..") && existsSync(modules)) {
      if (statSync(modules).isDirectory()) {
        const manifest = resolvePath(modules, "package.json");
        const main = existsSync(manifest) ? JSON.parse(readFileSync(manifest, "utf8")).main ?? "index.js" : "index.js";
        return load(find(resolvePath(modules, main)));
      }
      return load(find(modules));
    }
    throw new CapabilityError(`module ${specifier}`);
  };
  return (entry: string) => load(find(resolvePath(root, entry)));
}

function pickNode(exported: any): { execute: Function } {
  const candidates = [exported, ...Object.values(exported ?? {})];
  for (const candidate of candidates) {
    if (typeof candidate === "function" && typeof candidate.prototype?.execute === "function") {
      return new candidate();
    }
    if (candidate && typeof candidate === "object" && typeof (candidate as any).execute === "function") {
      return candidate as any;
    }
  }
  throw new CapabilityError("declarative nodes");
}

export const api = Object.freeze({ NodeOperationError, NodeApiError, NodeConnectionType });

export async function runCommunityNode(request: Request, bridge: Bridge): Promise<INodeExecutionData[][]> {
  if (!request.entry) throw new NodeOperationError(request.node, "node entry is missing");
  const root = resolvePath(request.packageRoot ?? "/input/package");
  const exported = loadPackage(root, api)(request.entry);
  const instance = pickNode(exported);
  const outputs = await instance.execute.call(createContext(request, bridge));
  if (!Array.isArray(outputs)) throw new NodeOperationError(request.node, "execute must return an array of outputs");
  return outputs.map((output, index) => normalizeItems(output, `output ${index}`));
}

export async function runCode(request: Request): Promise<INodeExecutionData[][]> {
  const parameters = request.parameters;
  const language = String(parameters.language ?? "javaScript");
  if (language.toLowerCase().startsWith("python")) {
    throw new NodeOperationError(request.node, "Python code nodes are not supported");
  }
  const code = parameters.jsCode;
  if (typeof code !== "string") throw new NodeOperationError(request.node, "jsCode is required");
  const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor;
  const run = new AsyncFunction("items", "$input", "$json", "$node", "$item", "$itemIndex", code);
  const items = request.items;
  const input = (current: INodeExecutionData[]) => ({
    all: () => current,
    first: () => current[0],
    last: () => current[current.length - 1],
    item: current[0],
  });
  const node = Object.freeze({ ...request.node, parameters: request.parameters });
  if (parameters.mode === "runOnceForEachItem") {
    const results: INodeExecutionData[] = [];
    for (let index = 0; index < items.length; index++) {
      const current = items[index];
      const produced = await run(items, input(items), current.json, node, current, index);
      if (produced === null || produced === undefined) continue;
      results.push(...normalizeItems([produced], "Code"));
    }
    return [results];
  }
  const produced = await run(items, input(items), items[0]?.json ?? {}, node, items[0], 0);
  return [normalizeItems(produced ?? [], "Code")];
}

/// Resolves once the runtime has accepted the whole message. Exiting before that can
/// truncate a large result on a pipe.
export function finish(write: (text: string, callback: (error?: Error | null) => void) => unknown, message: unknown): Promise<void> {
  return new Promise((resolve, reject) => {
    write(JSON.stringify(message) + "\n", (error) => (error ? reject(error) : resolve()));
  });
}

function lockdown(sendLog: (text: string) => void) {
  const forward = (...values: unknown[]) =>
    sendLog(values.map((value) => (typeof value === "string" ? value : JSON.stringify(value))).join(" ").slice(0, LOG_LIMIT));
  for (const method of ["log", "info", "warn", "error", "debug", "trace"] as const) {
    (console as any)[method] = forward;
  }
  const blocked = (name: string) => () => {
    throw new CapabilityError(name);
  };
  const global = globalThis as any;
  for (const name of ["fetch", "WebSocket", "XMLHttpRequest", "EventSource", "Worker", "navigator", "Bun"]) {
    try {
      Object.defineProperty(global, name, { configurable: false, get: blocked(name), set: () => {} });
    } catch {
      /* the container is the boundary; this only improves error messages */
    }
  }
  for (const name of ["binding", "dlopen", "kill", "chdir", "umask", "mainModule"]) {
    try {
      (process as any)[name] = blocked(`process.${name}`);
    } catch {
      /* ignore */
    }
  }
  try {
    for (const key of Object.keys(process.env)) delete process.env[key];
  } catch {
    /* ignore */
  }
}

async function main() {
  // Everything privileged is captured before the sandboxed code can run.
  const write = process.stdout.write.bind(process.stdout);
  const request: Request = JSON.parse(readFileSync("/input/request.json", "utf8"));
  const reader = (Bun as any).stdin.stream().getReader();
  const decoder = new TextDecoder();
  let buffered = "";
  const nextLine = async (): Promise<string> => {
    for (;;) {
      const newline = buffered.indexOf("\n");
      if (newline >= 0) {
        const line = buffered.slice(0, newline);
        buffered = buffered.slice(newline + 1);
        return line;
      }
      const chunk = await reader.read();
      if (chunk.done) throw new Error("host closed the bridge");
      buffered += decoder.decode(chunk.value, { stream: true });
    }
  };
  const send = (message: unknown) => {
    write(JSON.stringify(message) + "\n");
  };
  const bridge: Bridge = {
    send,
    async call(message) {
      send({ request: message });
      const reply = JSON.parse(await nextLine());
      if (reply?.response === undefined) throw new Error("bad host reply");
      return reply.response;
    },
  };
  lockdown((text) => send({ log: text }));
  try {
    const outputs = request.mode === "code" ? await runCode(request) : await runCommunityNode(request, bridge);
    await finish(write, { result: { outputs } });
  } catch (error) {
    await finish(write, { error: { message: sanitizeMessage(error) } }).catch(() => {});
  }
  process.exit(0);
}

if (typeof Bun !== "undefined" && (import.meta as any).main) {
  await main();
}
