// Runs the peer. The page asks with `{id, do, ...}` and gets `{id, done}` or
// `{id, wrong}`. Everything else that this says is an event.

import init, { Peer } from "./peerdrop_web.js";
import { Downloads } from "./downloads.js";
import { InUse, Opfs } from "./opfs.js";

const KEY = "web-key";
const hex = (bytes) => [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
const unhex = (text) => Uint8Array.from(text.match(/../g), (byte) => parseInt(byte, 16));
const fresh = () => hex(crypto.getRandomValues(new Uint8Array(32)));
const lost = () => postMessage({ event: "storage_lost" });
/** A transfer of many small files must not draw the list for each of them. */
const LIST_MS = 250;
const show = (download, port) => postMessage({ event: "download", download, port }, [port]);

let peer;
let store;
let engine;
let listing;

function list() {
  clearTimeout(listing);
  listing = undefined;
  postMessage({ event: "files", files: store.files() });
}

const can = {
  async start({ relay, name, open, downloads, key, maxBytes }) {
    const loading = init({ module_or_path: new URL("peerdrop_web_bg.wasm", import.meta.url) });
    if (!downloads) {
      try {
        store = await Opfs.start(lost, () => (listing ??= setTimeout(list, LIST_MS)));
      } catch (error) {
        if (error instanceof InUse) throw error;
      }
    }
    store ??= new Downloads(show);
    if (store.durable) {
      key = store.load(KEY) ?? fresh();
      if (!store.load(KEY)) store.save(KEY, key);
    }
    key ??= fresh();
    engine = await loading;
    // Only the build of interop/webrtc-trial has this.
    if (Peer.trial) (await import("./trial-worker.js")).begin(Peer);
    const tell = (said) => {
      const event = JSON.parse(said);
      postMessage(event);
      if (event.event === "received") list();
    };
    peer = await Peer.start(unhex(key), relay, store, name, open, maxBytes, tell);
    // Only a page without storage has to remember who it is, for a reload.
    return { durable: store.durable, key: store.durable ? undefined : key, files: store.files() };
  },
  link: () => peer.link(),
  direction: ({ link }) => peer.direction(link),
  fetch: ({ link, operation, delivery }) => peer.fetch(link, operation, delivery),
  answer: ({ question, accept, ids }) => peer.answer(question, accept, ids),
  send: ({ link, files, delivery, named }) => peer.send(link, files, delivery, named),
  cancel: ({ delivery, ids }) => peer.cancel(delivery, ids),
  pause: ({ delivery, ids }) => peer.pause(delivery, ids),
  file: ({ name }) => store.file(name),
  files: () => store.files(),
  // For tests.
  unfinished: () => store.unfinished(),
  memory: () => engine.memory.buffer.byteLength,
  async remove({ name }) {
    await store.drop(name);
    return store.files();
  },
};

addEventListener("message", async ({ data: { id, do: what, ...more } }) => {
  try {
    postMessage({ id, done: await can[what](more) });
  } catch (error) {
    postMessage({ id, wrong: String(error?.message ?? error), inUse: error instanceof InUse });
  }
});
