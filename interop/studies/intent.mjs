// A second decision model. Input is the generated synthetic corpus from test_text_intent.py.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

function canOfferOpen(text) {
  if (text.length > 2048 || !text.startsWith("https://")) return false;
  const [host, ...path] = text.slice(8).split("/");
  const domains = host.split(".");
  const suffix = domains.pop();
  return domains.length > 0 && /^[a-z]{2,63}$/.test(suffix)
    && domains.every(label => /^[a-z][a-z0-9]{0,62}$/.test(label))
    && path.every(part => /^[a-zA-Z0-9_-]*$/.test(part));
}

function decide(bytes, item, { negotiated = true, saved = true, gesture }) {
  const code = item["x-text-intent"];
  if (code != null && (!negotiated || item.kind !== "file" ||
      typeof code !== "string" || !/^[a-z0-9_-]{1,64}$/.test(code))) return "malformed";
  if (!saved) return "stop";
  if (item.mime !== "text/plain" || item.size !== bytes.length ||
      !bytes.length || bytes.length > 65536 || bytes.includes(0)) return "file";

  let text;
  try {
    text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch {
    return "file";
  }
  let action;
  if (code === "text") action = "show";
  else if (code === "clipboard") action = "copy";
  else if (code === "url" && canOfferOpen(text)) action = "open";
  else return "file";
  return (gesture === action ? "allow-" : "offer-") + action;
}

const cases = readFileSync(0, "utf8").trim().split("\n").map(line => JSON.parse(line));
for (const [name, hex, item, options, expected] of cases) {
  assert.equal(decide(Buffer.from(hex, "hex"), item, options), expected, name);
}
console.log(cases.length, "synthetic decisions matched");
