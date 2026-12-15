export const VERSION = 1;
export const MAX_FRAME_BYTES = 1024 * 1024;
const PREFIX_BYTES = 4;

export type Scope = readonly [workspace: number, generation: number, revision: number];

export type AboutView = {
  headline: string;
  version: string;
  commit?: string;
  iconId: "wu";
};

export type Message =
  | { kind: "hello"; payload: { feature: "about" } }
  | { kind: "mutation"; payload: AboutView }
  | { kind: "command"; payload: AboutView }
  | { kind: "ack"; payload: { for_message: "hello" | "mutation" } }
  | { kind: "failure"; payload: { reason: "unsupported" | "render_failed" } };

export type Envelope = {
  version: typeof VERSION;
  workspace: number;
  generation: number;
  revision: number;
  message: Message;
};

const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const encoder = new TextEncoder();

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasFields(
  value: unknown,
  required: readonly string[],
  optional: readonly string[] = [],
): value is Record<string, unknown> {
  return (
    isRecord(value) &&
    required.every((key) => Object.prototype.hasOwnProperty.call(value, key)) &&
    Object.keys(value).every((key) => required.includes(key) || optional.includes(key))
  );
}

function isAboutText(value: unknown): value is string {
  return (
    typeof value === "string" && value.length >= 1 && value.length <= 128 && !/[^ -~]/.test(value)
  );
}

function isAboutView(value: unknown): value is AboutView {
  return (
    hasFields(value, ["headline", "version", "iconId"], ["commit"]) &&
    isAboutText(value.headline) &&
    isAboutText(value.version) &&
    value.iconId === "wu" &&
    (!Object.prototype.hasOwnProperty.call(value, "commit") ||
      (typeof value.commit === "string" &&
        value.commit.length >= 1 &&
        value.commit.length <= 64 &&
        !/[^0-9a-fA-F]/.test(value.commit)))
  );
}

function isMessage(value: unknown): value is Message {
  if (!hasFields(value, ["kind", "payload"])) {
    return false;
  }
  const { kind, payload } = value;
  switch (kind) {
    case "hello":
      return hasFields(payload, ["feature"]) && payload.feature === "about";
    case "mutation":
    case "command":
      return isAboutView(payload);
    case "ack":
      return (
        hasFields(payload, ["for_message"]) &&
        (payload.for_message === "hello" || payload.for_message === "mutation")
      );
    case "failure":
      return (
        hasFields(payload, ["reason"]) &&
        (payload.reason === "unsupported" || payload.reason === "render_failed")
      );
    default:
      return false;
  }
}

function isEnvelope(value: unknown): value is Envelope {
  return (
    hasFields(value, ["version", "workspace", "generation", "revision", "message"]) &&
    value.version === VERSION &&
    [value.workspace, value.generation, value.revision].every(
      (number) =>
        typeof number === "number" && Number.isSafeInteger(number) && number >= 0,
    ) &&
    isMessage(value.message)
  );
}

function checkFrameLength(length: number): void {
  if (length === 0 || length > MAX_FRAME_BYTES) {
    throw new Error("Invalid channel frame length");
  }
}

function checkJsonTokens(source: string): void {
  // JSON.parse rounds numbers and keeps the last duplicate key. Check the original tokens.
  const tokens = /("(?:[^"\\]|\\[\s\S])*")\s*(:)?|(-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[Ee][+-]?\d+)?)|([{}])/g;
  const fields: Set<string>[] = [];
  for (const [, string, colon, number, brace] of source.matchAll(tokens)) {
    if (brace === "{") {
      fields.push(new Set());
    } else if (brace === "}") {
      fields.pop();
    } else if (string !== undefined && colon !== undefined) {
      const name: string = JSON.parse(string);
      const current = fields[fields.length - 1];
      if (current === undefined || current.has(name)) {
        throw new Error("Invalid channel envelope");
      }
      current.add(name);
    } else if (number !== undefined && /[^0-9]/.test(number)) {
      throw new Error("Invalid channel integer");
    }
  }
}

export function decode(bytes: Uint8Array): Envelope {
  checkFrameLength(bytes.byteLength);
  try {
    const source = decoder.decode(bytes);
    const envelope: unknown = JSON.parse(source);
    if (isEnvelope(envelope)) {
      checkJsonTokens(source);
      return envelope;
    }
  } catch {
    throw new Error("Invalid channel envelope");
  }
  throw new Error("Invalid channel envelope");
}

export function encode(envelope: Envelope): Uint8Array {
  if (!isEnvelope(envelope)) {
    throw new Error("Invalid channel envelope");
  }
  const bytes = encoder.encode(JSON.stringify(envelope));
  checkFrameLength(bytes.byteLength);
  return bytes;
}

export function readFrameLength(prefix: Uint8Array): number {
  if (prefix.byteLength !== PREFIX_BYTES) {
    throw new Error("Incomplete channel frame length");
  }
  const length = new DataView(prefix.buffer, prefix.byteOffset, PREFIX_BYTES).getUint32(0);
  checkFrameLength(length);
  return length;
}

export function decodeFrame(frame: Uint8Array): Envelope {
  const length = readFrameLength(frame.subarray(0, PREFIX_BYTES));
  if (frame.byteLength !== PREFIX_BYTES + length) {
    throw new Error("Invalid channel frame length");
  }
  return decode(frame.subarray(PREFIX_BYTES));
}

export function encodeFrame(envelope: Envelope): Uint8Array {
  const bytes = encode(envelope);
  const frame = new Uint8Array(PREFIX_BYTES + bytes.byteLength);
  new DataView(frame.buffer).setUint32(0, bytes.byteLength);
  frame.set(bytes, PREFIX_BYTES);
  return frame;
}

// Interactive children keep stdin open as a lifetime signal from Wu.
export async function* readRequest(
  input: AsyncIterable<Uint8Array> | Iterable<Uint8Array>,
  interactive: boolean,
): AsyncGenerator<Envelope> {
  const prefix = new Uint8Array(PREFIX_BYTES);
  let received = 0;
  let body: Uint8Array | undefined;
  for await (let chunk of input) {
    if (!body) {
      const part = chunk.subarray(0, PREFIX_BYTES - received);
      prefix.set(part, received);
      received += part.length;
      if (received < PREFIX_BYTES) continue;
      body = new Uint8Array(readFrameLength(prefix));
      received = 0;
      chunk = chunk.subarray(part.length);
    }
    if (received + chunk.length > body.length) throw new Error("Unexpected extra input");
    body.set(chunk, received);
    received += chunk.length;
    if (interactive && received === body.length && chunk.length) yield decode(body);
  }
  if (!body || received !== body.length) throw new Error("Incomplete request");
  if (interactive) throw new Error("About owner disconnected");
  yield decode(body);
}
