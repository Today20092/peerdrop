// The control messages of a peer without capabilities (peerdrop-v2.md §3, §4 and §6).

import { Broken, Gone, join } from "./mux.js";

const LARGEST = Number.MAX_SAFE_INTEGER;
const BAD = Symbol("a value that a field of the specification may not have");

/** JSON as §3.2 wants it: what `JSON.parse` lets pass is BAD, and so refused if the field means something. */
export function parse(bytes) {
  let text, value;
  try {
    text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
    JSON.parse(text);
    const tokens = text.match(/"[^"\\]*(?:\\.[^"\\]*)*"|[[\]{}:,]|[^\s[\]{}:,"]+/g);
    let at = 0;
    const read = () => {
      const token = tokens[at++];
      if (token === "{" || token === "[") {
        const list = token === "[" ? [] : null;
        const object = Object.create(null);
        const names = new Set();
        while (tokens[at] !== "}" && tokens[at] !== "]") {
          if (list) list.push(read());
          else {
            const name = read();
            at++; // the colon
            const field = read();
            if (names.has(name)) object[name] = BAD;
            else if (field !== null) object[name] = field;
            names.add(name);
          }
          if (tokens[at] === ",") at++;
        }
        at++;
        return list ?? object;
      }
      const plain = JSON.parse(token);
      if (typeof plain === "number") return /^\d+$/.test(token) && plain <= LARGEST ? plain : BAD;
      if (typeof plain === "string" && !plain.isWellFormed()) throw new SyntaxError("half a pair");
      return plain;
    };
    value = read();
  } catch {
    throw new Broken("not JSON");
  }
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new Broken("not an object");
  return value;
}

// --- What each field may hold ---

const test = (pattern) => (v) => typeof v === "string" && pattern.test(v);
export const isId = test(/^[A-Za-z0-9_-]{1,64}$/);
const isCode = test(/^[a-z0-9_-]{1,64}$/);
export const isHex = test(/^[0-9a-f]{64}$/);
const int = (low = 0, high = LARGEST) => (v) => Number.isInteger(v) && v >= low && v <= high;
const text = (most, least = 0) => (v) => typeof v === "string" && v.length >= least && [...v].length <= most;
const one = (...names) => (v) => names.includes(v);
const list = (least, most, check) => (v) =>
  Array.isArray(v) && v.length >= least && v.length <= most && v.every(check);
/** An object. A name that ends in `?` may be missing. */
const shape = (fields, also = () => true) => (v) =>
  v !== null && typeof v === "object" && !Array.isArray(v) &&
  Object.entries(fields).every(([name, check]) => {
    const field = v[name.replace("?", "")];
    return field === undefined ? name.endsWith("?") : check(field);
  }) && also(v);
const never = () => false; // a field of a capability that this peer does not have (§4.3)

export const LIMITS = {
  max_control_bytes: [4096, 65536],
  max_list_bytes: [65536, 2097152],
  max_items_per_page: [1, 10000],
  max_total_items: [1, 250000],
  max_concurrent_streams: [1, 64],
  max_path_bytes: [255, 1024],
};
const CAPS = { "max_file_bytes?": int(1), "max_transfer_bytes?": int(1), "max_concurrent_transfers?": int(1, 16) };
const limits = shape({
  ...Object.fromEntries(Object.entries(LIMITS).map(([name, bounds]) => [name, int(...bounds)])),
  ...CAPS,
});

const PAGES = { "manifest?": never, "page_index?": never, "first_item?": never, "total_pages?": never, "snapshot_blake3?": never };
const item = shape({
  id: isId, kind: isCode, path: (v) => typeof v === "string", "size?": int(), "seekable?": (v) => typeof v === "boolean",
  "modified_ms?": int(), "mime?": text(256), "blake3?": isHex,
});
const wanted = shape(
  { id: isId, "offset?": int(), "prefix_blake3?": isHex, "ranges?": never },
  (v) => !v.offset || v.prefix_blake3 !== undefined,
);
const result = shape(
  { id: isId, status: (v) => isCode(v) && v !== "unknown" && v !== "unconfirmed", "reason?": isCode },
  (v) => v.status !== "failed" || v.reason !== undefined,
);
const moved = shape({ id: isId, phase: isCode, "bytes_done?": int(), "bytes_verified?": int() });

/** Every message that may reach a peer without capabilities. */
const MESSAGES = {
  hello: shape(
    {
      protocol: one(2), capabilities: list(0, 64, text(64, 1)), limits,
      route_policy: one("auto", "direct_only", "local_only", "private_only"), "challenge?": isHex,
      "app?": text(256), "app_version?": text(256), "device_name?": text(256), "device_kind?": text(64),
    },
    (v) =>
      (!v.capabilities.includes("token") || v.challenge !== undefined) &&
      (!v.capabilities.includes("multi_transfer") || v.limits.max_concurrent_transfers !== undefined),
  ),
  offer: shape({
    transfer_id: isId, "delivery_id?": isId, items: list(1, 10000, item), ...PAGES,
    "auth?": shape({ token_id: (v) => typeof v === "string", mac: (v) => typeof v === "string" }),
  }),
  accept: shape({ transfer_id: isId, items: list(1, 10000, wanted), ...PAGES }),
  decline: shape({ "transfer_id?": isId, reason: isCode }),
  progress: shape(
    { transfer_id: isId, "items?": list(1, 64, moved), "phase?": one("waiting_consent") },
    (v) => (v.items === undefined) !== (v.phase === undefined),
  ),
  cancel: shape({ transfer_id: isId, reason: isCode, "item_ids?": never }),
  complete: shape({ transfer_id: isId, items: list(1, 10000, result), ...PAGES }),
};
const LISTS = ["offer", "accept", "complete"];

export function check(message) {
  if (typeof message.type !== "string" || !Object.hasOwn(MESSAGES, message.type)) throw new Broken("an unknown message");
  if (!MESSAGES[message.type](message)) throw new Broken(`a bad ${message.type}`);
  return message;
}

/** Rejects once `ms` are over. */
export function within(ms, work, what) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Gone(`no ${what} in time`)), ms);
  });
  return Promise.race([work, late]).finally(() => clearTimeout(timer));
}

/** Reads exact amounts from a stream. */
export class Reader {
  #held = [];
  #size = 0;
  constructor(stream) {
    this.stream = stream;
  }
  /** `count` bytes, or fewer if the stream ends before. */
  async take(count) {
    while (this.#size < count) {
      const part = await this.stream.read();
      if (!part) break;
      this.#held.push(part);
      this.#size += part.length;
    }
    const whole = join(this.#held);
    this.#held = [whole.subarray(count)];
    this.#size = Math.max(0, whole.length - count);
    return whole.subarray(0, count);
  }
  /** What comes next, or null at the end. */
  async some() {
    if (!this.#size) return this.stream.read();
    const part = join(this.#held);
    this.#held = [];
    this.#size = 0;
    return part;
  }
}

/** The control stream. */
export class Control {
  limits = { max_control_bytes: 4096, max_list_bytes: 4096 }; // until both `hello`s are there
  constructor(stream) {
    this.stream = stream;
    this.reader = new Reader(stream);
  }

  async send(message) {
    const body = new TextEncoder().encode(JSON.stringify(message));
    const whole = new Uint8Array(4 + body.length);
    new DataView(whole.buffer).setUint32(0, body.length);
    whole.set(body, 4);
    await this.stream.write(whole);
  }

  /** The next message, or null at the end. `lists()`: whether one with a list may come now (§3.1). */
  async receive(lists = () => false) {
    const head = await this.reader.take(4);
    if (!head.length) return null;
    if (head.length < 4) throw new Broken("half a message");
    const length = new DataView(head.buffer, head.byteOffset).getUint32(0);
    if (length > (lists() ? this.limits.max_list_bytes : this.limits.max_control_bytes)) throw new Broken("too long");
    const body = await this.reader.take(length);
    if (body.length < length) throw new Broken("half a message");
    const message = check(parse(body));
    if (!LISTS.includes(message.type) && length > this.limits.max_control_bytes) throw new Broken("too long");
    return message;
  }
}

/** What both peers can take (§4.5). */
export function effective(ours, theirs) {
  const both = {};
  for (const name of [...Object.keys(LIMITS), "max_file_bytes", "max_transfer_bytes"]) {
    both[name] = Math.min(ours[name] ?? Infinity, theirs[name] ?? Infinity);
  }
  return both;
}

/** Whether a receiver may write to this path (§6.3). */
export function isSafe(path, most) {
  return (
    new TextEncoder().encode(path).length <= most &&
    !/[\x00-\x1f\x7f\\]/.test(path) &&
    !/^[A-Za-z]:/.test(path) &&
    path.split("/").every((part) => part && part !== "." && part !== "..")
  );
}

/** Whether two items name the same place, or a file is also a folder (§6.3). */
export function contradicts(items) {
  const files = new Set(), all = new Set();
  for (const { kind, path } of items) {
    if (all.has(path)) return true;
    all.add(path);
    if (kind === "file") files.add(path);
  }
  for (const path of all) {
    for (let at = path.indexOf("/"); at > 0; at = path.indexOf("/", at + 1)) if (files.has(path.slice(0, at))) return true;
  }
  return false;
}
