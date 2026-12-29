// One transfer over one connection, for a peer without capabilities (peerdrop-v2.md §1.1).

import { Blake3 } from "./blake3.js";
import { Broken, DONE, Gone, PROTOCOL_ERROR } from "./mux.js";
import { check, contradicts, Control, effective, isId, isSafe, Reader, within } from "./wire.js";

const SECOND = 1000, MINUTE = 60 * SECOND;
const OURS = {
  max_control_bytes: 65536, max_list_bytes: 1048576, max_items_per_page: 1000, max_total_items: 1000,
  max_concurrent_streams: 4, max_path_bytes: 1024,
};
// shortcut: a page without storage of its own keeps what arrives until it hands it over. Raise this with OPFS.
export const MOST = 512 * 1024 * 1024;
const UNKNOWN = 2n ** 64n - 1n;
const PIECE = 256 * 1024; // bytes read from a file at once
const PART = 8 * 1024 * 1024; // bytes that go into one Blob, which the browser may move to the disk
const TRAILER = 32;

const greeting = (more) => ({
  type: "hello", protocol: 2, capabilities: [], limits: { ...OURS, ...more }, route_policy: "auto",
});

/** This page cannot tell a local network from another one (§5), so it stops where only that is allowed. */
const refusesRoute = (hello) => hello.route_policy === "local_only";

/** Runs `work`, and ends the connection the way that it ended. */
async function session(mux, work) {
  let code = DONE;
  try {
    return await work();
  } catch (error) {
    if (error instanceof Broken) code = PROTOCOL_ERROR;
    else if (!(error instanceof Gone)) console.error(error);
    return { error: error.message };
  } finally {
    mux.close(code);
  }
}

function header(transfer, item, size) {
  const [tid, iid] = [transfer, item].map((id) => new TextEncoder().encode(id));
  const head = new Uint8Array(26 + tid.length + iid.length);
  const view = new DataView(head.buffer);
  head.set([0x50, 0x44, 0x44, 0x32]);
  view.setUint16(6, tid.length);
  head.set(tid, 8);
  view.setUint16(8 + tid.length, iid.length);
  head.set(iid, 10 + tid.length);
  view.setBigUint64(18 + tid.length + iid.length, BigInt(size));
  return head;
}

/**
 * Offers `files`, each `{ path, file, modified }`, and sends what the other peer accepts.
 * Returns `{ items: { path: status } }`, `{ declined }` or `{ error }`. `report(path, bytes)` hears of progress.
 */
export async function send(mux, files, { labels = {}, report = () => {} } = {}) {
  const items = files.map(({ path, file, modified }, i) => ({
    id: String(i + 1), kind: "file", path, size: file.size,
    ...(Number.isSafeInteger(modified) && modified >= 0 && { modified_ms: modified }),
  }));
  const transfer = crypto.randomUUID();
  const whole = new Set(); // ids that left in full
  let accepted = null, results = null;

  const outcome = await session(mux, async () => {
    const control = new Control(await mux.openBi());
    await control.send({ ...greeting(), ...labels });
    const hello = await within(30 * SECOND, control.receive(), "greeting");
    if (hello?.type === "decline") return { declined: hello.reason };
    if (hello?.type !== "hello") throw hello ? new Broken("no greeting") : new Gone("no greeting");
    if (refusesRoute(hello)) return { declined: "route_policy" };
    const limits = (control.limits = effective(OURS, hello.limits));

    const offered = { type: "offer", transfer_id: transfer, items };
    const failed = items.map(({ id }) => ({ id, status: "failed", reason: "hash_mismatch" }));
    const size = (message) => new TextEncoder().encode(JSON.stringify(message)).length;
    if (
      items.length > Math.min(limits.max_items_per_page, limits.max_total_items) ||
      Math.max(size(offered), size({ ...offered, type: "complete", items: failed })) > limits.max_list_bytes ||
      items.some((i) => i.size > limits.max_file_bytes || !isSafe(i.path, limits.max_path_bytes)) ||
      items.reduce((sum, i) => sum + i.size, 0) > limits.max_transfer_bytes
    ) {
      return { declined: "too_large" };
    }
    await control.send(offered);

    const known = new Map(items.map((i) => [i.id, i]));
    const mine = (message) => {
      if (!message) throw new Gone("the other device left");
      if (message.transfer_id !== undefined && message.transfer_id !== transfer) throw new Broken("another transfer");
      return message;
    };
    const finished = (message) => {
      const ids = new Set(message.items.map((i) => i.id));
      if (message.items.length !== items.length || ids.size !== items.length || !items.every((i) => ids.has(i.id))) {
        throw new Broken("not one result for each item");
      }
      results = new Map(message.items.map((i) => [i.id, i]));
    };

    const answer = async () => {
      for (;;) {
        const message = mine(await control.receive(() => true));
        if (message.type !== "progress") return message;
      }
    };
    const said = await within(11 * MINUTE, answer(), "answer");
    if (said.type === "decline") return { declined: said.reason };
    if (said.type === "complete") return finished(said);
    if (said.type !== "accept") throw new Broken("no answer");
    const seen = new Set();
    for (const { id, offset = 0 } of said.items) {
      if (!known.has(id) || seen.has(id) || offset > known.get(id).size) throw new Broken("a bad request");
      seen.add(id);
    }
    accepted = said.items.map(({ id }) => known.get(id));

    // Files leave while messages arrive. Whatever ends the messages ends the files too.
    let over = false;
    let moved = performance.now();
    const open = new Set();
    const queue = [...accepted];
    const worker = async () => {
      for (let item; !over && (item = queue.shift()); ) {
        const stream = await mux.openUni();
        open.add(stream);
        try {
          await stream.write(header(transfer, item.id, item.size));
          const { file } = files[Number(item.id) - 1];
          const hash = new Blake3();
          try {
            for (let at = 0; at < item.size && !over; at += PIECE) {
              const piece = new Uint8Array(await file.slice(at, at + PIECE).arrayBuffer());
              hash.update(piece);
              await stream.write(piece);
              moved = performance.now();
              report(item.path, at + piece.length);
            }
            if (!over) await stream.write(hash.digest());
          } catch (error) {
            // The file changed or cannot be read. A short stream says so (§7.6).
            if (error instanceof Gone) throw error;
            await stream.finish();
            continue;
          }
          if (over) stream.reset(DONE);
          else {
            await stream.finish();
            whole.add(item.id);
          }
        } catch (error) {
          if (!(error instanceof Gone)) throw error;
          mux.alive(); // else the other peer did not want the rest of this file
        } finally {
          open.delete(stream);
        }
      }
    };
    const sending = Promise.all(Array.from({ length: limits.max_concurrent_streams }, worker));
    const listening = (async () => {
      for (;;) {
        const message = mine(await control.receive(() => true));
        moved = performance.now();
        if (message.type === "complete") return finished(message);
        if (message.type === "cancel") {
          over = true;
          open.forEach((stream) => stream.reset(DONE));
        } else if (message.type !== "progress") throw new Broken("not now");
      }
    })();
    const watching = Promise.withResolvers();
    const clock = setInterval(() => {
      if (performance.now() - moved > 10 * MINUTE) watching.reject(new Gone("nothing moves any more"));
    }, SECOND);
    try {
      await Promise.race([listening, watching.promise, sending.then(() => listening)]);
    } finally {
      clearInterval(clock);
      over = true;
      sending.catch(() => {});
      listening.catch(() => {});
    }
  });

  if (!accepted && !results) return outcome;
  const status = ({ id }) => {
    const known = results?.get(id);
    if (known) return known.status === "failed" ? `failed:${known.reason}` : known.status;
    return whole.has(id) ? "unconfirmed" : "not_delivered";
  };
  return { ...outcome, items: Object.fromEntries(items.map((i) => [i.path, status(i)])) };
}

/** Reads one data stream up to its body. Null if this transfer does not want it. */
async function opened(stream, transfer, wanted) {
  const reader = new Reader(stream);
  const exact = async (count) => {
    const bytes = await reader.take(count);
    if (bytes.length < count) throw new Broken("the stream ends inside its header");
    return new DataView(bytes.buffer, bytes.byteOffset, count);
  };
  const name = async () => {
    const length = (await exact(2)).getUint16(0);
    if (length < 1 || length > 64) throw new Broken("a bad id");
    const id = new TextDecoder("latin1").decode(await exact(length));
    if (!isId(id)) throw new Broken("a bad id");
    return id;
  };
  const start = await exact(6);
  if (start.getUint32(0) !== 0x50444432 || start.getUint8(4) > 1 || start.getUint8(5)) throw new Broken("a bad header");
  const [tid, iid] = [await name(), await name()];
  const rest = await exact(16);
  const [offset, length] = [rest.getBigUint64(0), rest.getBigUint64(8)];
  const mode = start.getUint8(4);
  if (length === UNKNOWN ? offset || mode : offset + length > BigInt(Number.MAX_SAFE_INTEGER)) throw new Broken("a bad length");
  if (mode && offset % 16384n) throw new Broken("a bad offset");
  const item = tid === transfer && !mode ? wanted.get(iid) : undefined;
  wanted.delete(item?.id); // one stream for each file
  return item ? { item, reader, offset, length } : null;
}

/** The bytes of a file, checked, or the reason why there is none. */
async function body({ item, reader, offset, length }, room, moved) {
  if (offset !== 0n || length !== (item.size === undefined ? UNKNOWN : BigInt(item.size))) return { reason: "not_received" };
  const hash = new Blake3();
  const blobs = [];
  let parts = [], held = 0, size = 0;
  const keep = (bytes) => {
    if (!bytes.length) return;
    hash.update(bytes);
    parts.push(bytes);
    size += bytes.length;
    held += bytes.length;
    if (held >= PART) {
      blobs.push(new Blob(parts));
      [parts, held] = [[], 0];
    }
  };
  let tail = new Uint8Array(); // at the end, the digest that the sender made
  for (let part; (part = await reader.some()); ) {
    moved(item, size);
    const both = new Uint8Array(tail.length + part.length);
    both.set(tail);
    both.set(part, tail.length);
    const ready = Math.max(0, both.length - TRAILER);
    if (item.size !== undefined && size + ready > item.size) return { reason: "not_received" };
    if (!room(ready)) return { reason: "too_large" };
    keep(both.subarray(0, ready));
    tail = both.slice(ready);
  }
  if (item.size !== undefined && (size !== item.size || tail.length !== TRAILER)) return { reason: "not_received" };
  const digest = hash.digest().toHex();
  if (tail.toHex() !== digest || (item.blake3 ?? digest) !== digest) return { reason: "hash_mismatch" };
  return { blob: new Blob([...blobs, ...parts]) };
}

/**
 * Waits for an offer. `ask(items)` is the person's answer: true, false or the ids to take. `save(item, blob)` hands a
 * file over. This page cannot see what the browser does with it, so it only ever says "received" (§6.8).
 */
export async function receive(mux, { ask, save, report = () => {} }) {
  const statuses = {};
  const outcome = await session(mux, async () => {
    const control = new Control(await within(30 * SECOND, mux.acceptBi(), "greeting"));
    const hello = await within(30 * SECOND, control.receive(), "greeting");
    if (hello?.type !== "hello") throw hello ? new Broken("no greeting") : new Gone("no greeting");
    if (refusesRoute(hello)) {
      await control.send({ type: "decline", reason: "route_policy" });
      await within(15 * SECOND, mux.closed, "goodbye").catch(() => {});
      return { declined: "route_policy" };
    }
    const mine = greeting({ max_transfer_bytes: MOST });
    await control.send(mine);
    const limits = (control.limits = effective(mine.limits, hello.limits));
    const used = new Set();
    let declined, answered = true;
    // The next message that means something. It is read while the person decides, so a cancel takes the question back.
    const coming = async () => {
      for (;;) {
        const message = await control.receive(() => answered);
        if (message?.type !== "progress") return message;
      }
    };

    let next = coming();
    for (;;) {
      const offer = await within(30 * SECOND, next, "offer").catch((error) => {
        if (declined && error instanceof Gone) return null; // it had its answer
        throw error;
      });
      if (!offer) return { declined };
      if (declined && offer.type === "cancel") {
        next = coming(); // it crossed the answer
        continue;
      }
      if (offer.type !== "offer" || used.has(offer.transfer_id)) throw new Broken("no offer");
      const { transfer_id, items } = offer;
      used.add(transfer_id);
      if (new Set(items.map((i) => i.id)).size !== items.length || items.length > limits.max_items_per_page) {
        throw new Broken("a bad offer");
      }
      answered = false;
      next = coming();
      next.catch(() => {}); // whoever waits for it hears of it
      const decline = (reason) => {
        declined = reason;
        answered = true;
        return control.send({ type: "decline", transfer_id, reason });
      };
      const wanted = items.filter((i) => i.kind === "file" && isSafe(i.path, limits.max_path_bytes));
      if (offer.auth) await decline("token_invalid");
      else if (contradicts(items)) await decline("manifest_invalid");
      else if (!wanted.length) await decline("unsupported");
      else if (wanted.reduce((sum, i) => sum + (i.size ?? 0), 0) > limits.max_transfer_bytes) await decline("too_large");
      else {
        const asked = within(10 * MINUTE, ask(wanted), "answer").catch((error) => {
          if (error instanceof Gone) return null;
          throw error;
        });
        const cancelled = next.then((message) => {
          if (!message) throw new Gone("the other device left");
          if (message.type !== "cancel" || message.transfer_id !== transfer_id) throw new Broken("not now");
          return message;
        });
        const answer = await Promise.race([asked, cancelled]);
        if (answer?.type === "cancel") return { cancelled: true };
        const chosen = answer === true ? wanted : wanted.filter((i) => answer && answer.includes(i.id));
        if (chosen.length) return transferred(offer, chosen, cancelled);
        cancelled.catch(() => {}); // what comes now is another offer
        await decline(answer === null ? "no_answer" : "user_declined");
      }
    }

    async function transferred({ transfer_id, items }, chosen, cancelled) {
      const results = new Map(items.map((i) => [i.id, { id: i.id, status: "skipped" }]));
      const waiting = new Map(chosen.map((i) => [i.id, i]));
      const open = new Map(waiting);
      const all = Promise.withResolvers();
      let moved = performance.now(), room = limits.max_transfer_bytes, over = false;
      const settle = (item, result) => {
        if (!waiting.delete(item.id)) return;
        results.set(item.id, { id: item.id, ...result });
        statuses[item.path] = result.reason ? `failed:${result.reason}` : result.status;
        if (!waiting.size) all.resolve();
      };
      const settleAll = (result) => [...waiting.values()].forEach((item) => settle(item, result));
      await control.send({ type: "accept", transfer_id, items: chosen.map(({ id }) => ({ id })) });

      const one = async (stream) => {
        let found = null;
        try {
          found = await opened(stream, transfer_id, open);
          if (!found) return stream.stop(DONE);
          const got = await body(
            found,
            (count) => (room -= count) >= 0,
            (item, size) => {
              moved = performance.now();
              report(item.path, size);
            },
          );
          if (over) return;
          if (got.reason) {
            stream.stop(DONE);
            return settle(found.item, { status: "failed", reason: got.reason });
          }
          try {
            await save(found.item, got.blob);
          } catch {
            return settle(found.item, { status: "failed", reason: "not_saved" });
          }
          settle(found.item, { status: "received" });
        } catch (error) {
          if (error instanceof Broken) return all.reject(error);
          if (!(error instanceof Gone)) throw error;
          // A reset can overtake the cancel that it belongs to (§7.6).
          if (found) setTimeout(() => settle(found.item, { status: "failed", reason: "not_received" }), SECOND);
        }
      };
      const streams = (async () => {
        for (;;) one(await mux.acceptUni()).catch(all.reject);
      })();
      streams.catch(all.reject);
      cancelled.then(() => {
        over = true;
        settleAll({ status: "cancelled" });
      }, all.reject);
      const clock = setInterval(() => {
        if (performance.now() - moved > MINUTE) settleAll({ status: "failed", reason: "not_received" });
      }, SECOND);
      try {
        await all.promise;
      } finally {
        over = true;
        clearInterval(clock);
      }
      await control.send(check({ type: "complete", transfer_id, items: [...results.values()] }));
      await within(15 * SECOND, mux.closed, "goodbye").catch(() => {});
      return {};
    }
  });
  return Object.keys(statuses).length ? { ...outcome, items: statuses } : outcome;
}
