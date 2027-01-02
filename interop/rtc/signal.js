// Who is on the other side, and how to reach them: docs/protocol/extensions/rtc-binding.md, sections 1 to 3.

import { isHex } from "./wire.js";
import { Broken, Gone, LARGEST, Mux } from "./mux.js";

const DOMAIN = new TextEncoder().encode("peerdrop/rtc/v1\0");
const HEAD = "pdrtc1.";
const LONGEST = 8192; // characters of a code
const CANDIDATES = 16;
const GATHER = 3000, CONNECT = 60_000, GOODBYE = 2000; // milliseconds
const FULL = 1 << 20; // bytes that the browser may hold for the channel

const hex = (bytes) => new Uint8Array(bytes).toHex();
const base64 = (bytes) => new Uint8Array(bytes).toBase64({ alphabet: "base64url", omitPadding: true });
const joined = (...parts) => new Blob(parts).arrayBuffer();
const sha256 = async (bytes) => hex(await crypto.subtle.digest("SHA-256", bytes));

/** A new key. Not even this page can read its private half. */
export async function newIdentity() {
  const keys = await crypto.subtle.generateKey("Ed25519", false, ["sign", "verify"]);
  return { keys, id: hex(await crypto.subtle.exportKey("raw", keys.publicKey)) };
}

async function seal(me, payload) {
  const bytes = new TextEncoder().encode(JSON.stringify(payload));
  const mark = await crypto.subtle.sign("Ed25519", me.keys.privateKey, await joined(DOMAIN, bytes));
  return { code: `${HEAD}${base64(bytes)}.${base64(mark)}`, hash: await sha256(bytes) };
}

const matches = (pattern) => (v) => typeof v === "string" && pattern.test(v);
const candidate = (v) =>
  v !== null && typeof v === "object" &&
  matches(/^(\d{1,3}(\.\d{1,3}){3}|[0-9a-f:]{2,39}|[0-9a-f-]{36}\.local)$/)(v.ip) &&
  Number.isInteger(v.port) && v.port > 0 && v.port < 65536 &&
  Number.isInteger(v.priority) && v.priority > 0 && v.priority < 2 ** 32 &&
  (v.type === "host" || v.type === "srflx");
const FIELDS = {
  v: (v) => v === 1,
  kind: (v) => v === "offer" || v === "answer",
  from: isHex,
  to: isHex,
  ufrag: matches(/^[A-Za-z0-9+/]{4,256}$/),
  pwd: matches(/^[A-Za-z0-9+/]{22,256}$/),
  fingerprint: isHex,
  candidates: (v) => Array.isArray(v) && v.length > 0 && v.length <= CANDIDATES && v.every(candidate),
};

/** What a code says, once its signature and every field are checked. */
export async function open(code, kind, to) {
  let payload, bytes, mark, key;
  try {
    const [text, sign, more] = code.trim().slice(HEAD.length).split(".");
    if (code.length > LONGEST || !code.trim().startsWith(HEAD) || more !== undefined) throw new Error();
    [bytes, mark] = [text, sign].map((part) => Uint8Array.fromBase64(part, { alphabet: "base64url" }));
    payload = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
    if (!Object.entries(FIELDS).every(([name, check]) => check(payload[name]))) throw new Error();
    key = await crypto.subtle.importKey("raw", Uint8Array.fromHex(payload.from), "Ed25519", false, ["verify"]);
  } catch {
    throw new Broken("this is no code of the other device");
  }
  if (!(await crypto.subtle.verify("Ed25519", key, mark, await joined(DOMAIN, bytes)))) throw new Broken("a false signature");
  if (payload.kind !== kind || payload.to !== to) throw new Broken("this code is for somebody else");
  return { ...payload, hash: await sha256(bytes) };
}

/** Never text of the other device as it came: only fields that were checked. */
export function description({ kind, ufrag, pwd, fingerprint, candidates }) {
  const pairs = fingerprint.toUpperCase().match(/../g).join(":");
  const lines = [
    "v=0", "o=- 1 1 IN IP4 127.0.0.1", "s=-", "t=0 0", "a=group:BUNDLE 0",
    "m=application 9 UDP/DTLS/SCTP webrtc-datachannel", "c=IN IP4 0.0.0.0", "a=mid:0",
    `a=ice-ufrag:${ufrag}`, `a=ice-pwd:${pwd}`, `a=fingerprint:sha-256 ${pairs}`,
    `a=setup:${kind === "offer" ? "actpass" : "active"}`, "a=sctp-port:5000", "a=max-message-size:65536",
    ...candidates.map((c, i) => {
      const via = c.type === "srflx" ? " raddr 0.0.0.0 rport 0" : "";
      return `a=candidate:${i + 1} 1 udp ${c.priority} ${c.ip} ${c.port} typ ${c.type}${via}`;
    }),
  ];
  return { type: kind, sdp: lines.join("\r\n") + "\r\n" };
}

/** What this browser would tell the other one. */
export async function gathered(pc) {
  await pc.setLocalDescription();
  await Promise.race([
    new Promise((done) => {
      const look = () => pc.iceGatheringState === "complete" && done();
      pc.addEventListener("icegatheringstatechange", look);
      look();
    }),
    new Promise((done) => setTimeout(done, GATHER)),
  ]);
  const { sdp } = pc.localDescription;
  const value = (name) => sdp.match(new RegExp(`^a=${name}:(.*?)\\r?$`, "m"))?.[1];
  const candidates = [...sdp.matchAll(/^a=candidate:\S+ 1 udp (\d+) (\S+) (\d+) typ (host|srflx)/gim)]
    .slice(0, CANDIDATES)
    .map(([, priority, ip, port, type]) => ({ ip: ip.toLowerCase(), port: Number(port), priority: Number(priority), type }));
  const fingerprint = value("fingerprint").replace(/^sha-256 /i, "").replaceAll(":", "").toLowerCase();
  if (!candidates.length) throw new Gone("this browser found no way to the network");
  return { ufrag: value("ice-ufrag"), pwd: value("ice-pwd"), fingerprint, candidates };
}

/** No server of any kind: only addresses of the two devices themselves. */
function prepare() {
  const pc = new RTCPeerConnection({ iceServers: [] });
  const channel = pc.createDataChannel("peerdrop", { negotiated: true, id: 0, ordered: true });
  channel.binaryType = "arraybuffer";
  return { pc, channel };
}

/** The connection, once both devices proved that they hold the certificates of their codes. */
function connected({ pc, channel }, initiator, ms = CONNECT) {
  return new Promise((resolve, reject) => {
    let mux;
    const give = (what) => {
      pc.close();
      reject(new Gone(what));
      mux?.lost();
    };
    const timer = setTimeout(() => give("the devices found no direct way to each other"), ms);
    const early = []; // what arrives between the open channel and the session
    channel.onopen = () => {
      clearTimeout(timer);
      mux = new Mux(adapter(pc, channel), initiator);
      early.forEach((data) => mux.read(data));
      resolve(mux);
    };
    channel.onmessage = ({ data }) => {
      const bytes = data instanceof ArrayBuffer && data.byteLength <= LARGEST ? new Uint8Array(data) : null;
      if (!mux) early.push(bytes ?? new Uint8Array(LARGEST).fill(255));
      else if (bytes) mux.read(bytes);
      else mux.close(1);
    };
    channel.onclose = () => (mux ? mux.lost() : give("the connection ended"));
    pc.ondatachannel = () => (mux ? mux.close(1) : give("an unknown channel"));
    pc.onconnectionstatechange = () => pc.connectionState === "failed" && give("the devices found no direct way to each other");
  });
}

function adapter(pc, channel) {
  channel.bufferedAmountLowThreshold = FULL / 2;
  const until = (event, ms) =>
    new Promise((done) => {
      channel.addEventListener(event, done, { once: true });
      channel.addEventListener("close", done, { once: true });
      if (ms) setTimeout(done, ms);
    });
  return {
    async write(bytes) {
      channel.send(bytes); // throws once the channel is closed
      if (channel.bufferedAmount >= FULL) await until("bufferedamountlow");
    },
    async close() {
      if (channel.readyState === "open") {
        const closed = until("close", GOODBYE);
        channel.close(); // sends what waits first
        await closed;
      }
      pc.close();
    },
    abort: () => pc.close(),
  };
}

/** Starts a connection to the peer `to`. Bring `code` there, and its answer into `finish`. */
export async function offer(me, to) {
  const link = prepare();
  let mine;
  try {
    mine = await seal(me, { v: 1, kind: "offer", from: me.id, to, ...(await gathered(link.pc)) });
  } catch (error) {
    link.pc.close();
    throw error;
  }
  return {
    code: mine.code,
    async finish(code) {
      const theirs = await open(code, "answer", me.id);
      if (theirs.from !== to || theirs.offer !== mine.hash) throw new Broken("this answers something else");
      const mux = connected(link, true);
      await link.pc.setRemoteDescription(description(theirs));
      return mux;
    },
    cancel: () => link.pc.close(),
  };
}

/** Answers a code. `opened` is the connection, once the other device has the answer. */
export async function answer(me, code) {
  const theirs = await open(code, "offer", me.id);
  const link = prepare();
  const mux = connected(link, false);
  mux.catch(() => {}); // whoever waits for it hears of it
  await link.pc.setRemoteDescription(description(theirs));
  const mine = await seal(me, {
    v: 1, kind: "answer", from: me.id, to: theirs.from, offer: theirs.hash, ...(await gathered(link.pc)),
  });
  return { code: mine.code, from: theirs.from, opened: mux };
}
