// @ts-check
import { readFileSync } from "node:fs";

// Decode a bounded §3.2 payload. Inspect spellings before JSON.parse folds keys and numbers.
/** @param {Uint8Array} payload */
function valid(payload) {
  try {
    const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(payload);
    const object = JSON.parse(text);
    if (object === null || typeof object !== "object" || Array.isArray(object)) return false;
    /** @type {Set<string>[]} */
    const keys = [];
    const tokens = /("(?:[^"\\]|\\.)*")(\s*:)?|[{}]|-?\d[\d.eE+-]*/g;
    for (const match of text.matchAll(tokens)) {
      const token = match[0];
      if (token === "{") keys.push(new Set());
      else if (token === "}") keys.pop();
      else if (match[1]) {
        const value = JSON.parse(match[1]);
        if (/[\ud800-\udfff]/u.test(value)) return false;
        if (match[2]) {
          const fields = keys.at(-1);
          if (!fields || fields.has(value)) return false;
          fields.add(value);
        }
      } else if (!/^\d+$/.test(token) || !Number.isSafeInteger(Number(token))) return false;
    }
    return true;
  } catch {
    return false;
  }
}

for (const line of readFileSync(0, "utf8").split("\n").slice(0, -1)) {
  process.stdout.write(valid(Buffer.from(line, "base64")) ? "valid\n" : "malformed\n");
}
