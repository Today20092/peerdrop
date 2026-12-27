// The page that `interop/python/rtc.py` serves. That program also carries the two codes.

import { Blake3 } from "./blake3.js";
import { receive, send } from "./session.js";
import { answer, newIdentity, offer } from "./signal.js";

const $ = (id) => document.getElementById(id);
const say = (text, bad = false) => {
  $("status").textContent = text;
  $("status").classList.toggle("bad", bad);
};
const ENDS = {
  saved: "saved on the other device", received: "received", skipped: "not wanted", cancelled: "cancelled",
  unconfirmed: "sent, but the other device never confirmed it", not_delivered: "not delivered",
};
const WHY = {
  user_declined: "The other device said no.", no_answer: "Nobody answered on the other device.",
  too_large: "This is more than the other device takes.", busy: "The other device is busy. Try again.",
  unauthorized: "The other device only takes files from devices on its own network.",
  route_policy: "The other device only allows a connection that this browser cannot promise.",
};

/** The number that people compare (peerdrop-v2.md §8.1). */
export function fingerprint(id) {
  const digest = new DataView(new Blake3().update(join("peerdrop/fingerprint/v2\0", id)).digest().buffer);
  const groups = [];
  // shortcut: 8 words. More than 5 that are passed over happens once in 10^29 keys.
  for (let at = 0; at < 32 && groups.length < 3; at += 4) {
    const word = digest.getUint32(at);
    if (word < 4294960000) groups.push(String(word % 10000).padStart(4, "0"));
  }
  return groups.join("-");
}

function join(domain, id) {
  const start = new TextEncoder().encode(domain);
  const whole = new Uint8Array(start.length + 32);
  whole.set(start);
  whole.set(Uint8Array.fromHex(id), start.length);
  return whole;
}

/** The same key each time, so that the other device can know this browser again. */
async function identity() {
  const db = await new Promise((resolve, reject) => {
    const opening = indexedDB.open("peerdrop-rtc", 1);
    opening.onupgradeneeded = () => opening.result.createObjectStore("keys");
    opening.onsuccess = () => resolve(opening.result);
    opening.onerror = () => reject(opening.error);
  });
  const run = (mode, work) =>
    new Promise((resolve, reject) => {
      const change = db.transaction("keys", mode);
      const asked = work(change.objectStore("keys"));
      change.oncomplete = () => resolve(asked.result);
      change.onabort = () => reject(change.error);
    });
  const fresh = await newIdentity();
  // `add` fails if another tab was faster. Then that one's key counts.
  await run("readwrite", (keys) => keys.add(fresh, "me")).catch(() => {});
  return run("readonly", (keys) => keys.get("me"));
}

async function post(path, body) {
  const answered = await fetch(path, { method: "POST", body });
  if (!answered.ok) throw new Error(await answered.text());
  return answered.text();
}

const size = (bytes) =>
  bytes === undefined ? "unknown size" : new Intl.NumberFormat("en", { notation: "compact", style: "unit", unit: "byte", unitDisplay: "narrow" }).format(bytes);

function list(id, lines) {
  $(id).replaceChildren(...lines.map((text) => Object.assign(document.createElement("li"), { textContent: text })));
}

/** Counts all files together. */
function counter(total) {
  const done = new Map();
  $("progress").hidden = false;
  if (total) $("progress").max = total;
  return (path, bytes) => {
    done.set(path, bytes);
    if (total) $("progress").value = [...done.values()].reduce((a, b) => a + b, 0);
  };
}

function show(out) {
  $("progress").hidden = true;
  const items = Object.entries(out.items ?? {});
  list("results", items.map(([path, end]) => `${path}: ${ENDS[end] ?? "failed"}`));
  const good = items.length > 0 && items.every(([, end]) => end === "saved" || end === "received");
  if (good) return say("Done.");
  if (out.declined === "mine") return say("You said no.");
  if (out.declined) return say(WHY[out.declined] ?? "The other device did not take the files.", true);
  say(out.cancelled ? "The other device cancelled." : `Not everything arrived. ${out.error ?? ""}`, true);
}

/** Runs one attempt, with its button off for as long. */
async function attempt(button, work) {
  button.disabled = true;
  list("results", []);
  try {
    await work();
  } catch (error) {
    $("progress").hidden = true;
    say(`That did not work: ${error.message}`, true);
  } finally {
    button.disabled = false;
  }
}

function download(item, blob) {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(blob);
  link.download = item.path.split("/").pop();
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 60_000);
}

/** Asks the person. */
function ask(items) {
  list("offered", items.map((i) => `${i.path} (${size(i.size)})`));
  $("question").hidden = false;
  $("question").querySelector("h2").focus();
  say("Waiting for your answer.");
  return new Promise((resolve) => {
    const said = (yes) => () => {
      $("question").hidden = true;
      if (yes) say("Receiving…");
      resolve(yes);
    };
    $("yes").onclick = said(true);
    $("no").onclick = said(false);
  });
}

async function start() {
  if (!globalThis.crypto?.subtle || !globalThis.RTCPeerConnection || !Uint8Array.fromHex) {
    return say("This needs a current browser, and an address that starts with https:// or http://localhost.", true);
  }
  const [me, other] = await Promise.all([identity(), fetch("peer.json").then((r) => r.json())]);
  $("mine").textContent = fingerprint(me.id);
  $("theirs").textContent = fingerprint(other.id);
  $(other.sends ? "receive" : "send").hidden = false;
  say("Ready.");

  $("send").querySelector("form").onsubmit = (event) => {
    event.preventDefault();
    attempt(event.submitter, async () => {
      const files = [...$("files").files].map((file) => ({ path: file.name, file, modified: file.lastModified }));
      say("Connecting…");
      const link = await offer(me, other.id);
      let mux;
      try {
        mux = await link.finish(await post("offer", link.code));
      } catch (error) {
        link.cancel();
        throw error;
      }
      say("Connected. The other device has to say yes.");
      const count = counter(files.reduce((sum, { file }) => sum + file.size, 0));
      show(await send(mux, files, { report: (...moved) => (say("Sending…"), count(...moved)) }));
    });
  };
  $("look").onclick = ({ target }) =>
    attempt(target, async () => {
      say("Connecting…");
      const link = await answer(me, await post("start", me.id));
      if (link.from !== other.id) throw new Error("another device answered");
      await post("answer", link.code);
      const asked = async (items) => {
        const yes = await ask(items);
        if (yes) report = counter(items.reduce((sum, i) => sum + (i.size ?? 0), 0));
        return yes;
      };
      let report = () => {};
      const out = await receive(await link.opened, { ask: asked, save: download, report: (...m) => report(...m) });
      $("question").hidden = true;
      show(out.declined === "user_declined" ? { declined: "mine" } : out);
    });
}

start().catch((error) => say(`This page could not start: ${error.message}`, true));
