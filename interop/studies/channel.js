// Generic data-channel measurement only. No PeerDrop session, identity, storage or network service.
import { blake3 } from "@noble/hashes/blake3.js";
import { bytesToHex } from "@noble/hashes/utils.js";

const high = 65536;
const total = 1 << 20;

function sample(offset, size) {
  const block = new Uint8Array(Math.min(size, total - offset));
  for (let i = 0; i < block.length; ++i) block[i] = (offset + i) % 251;
  return block;
}

// Run separately so a browser with no ICE candidate can still exercise the byte verifier.
globalThis.byteStudy = function () {
  const start = performance.now();
  const hash = blake3.create();
  for (let i = 0; i < total; i += 16384) hash.update(sample(i, 16384));
  return { digest: bytesToHex(hash.digest()), elapsed: performance.now() - start };
};

function once(target, event) {
  return new Promise((resolve, reject) => {
    const controller = new AbortController();
    const finish = (handle) => (value) => {
      controller.abort();
      handle(value);
    };
    target.addEventListener(event, finish(resolve), { signal: controller.signal });
    target.addEventListener("error", finish(reject), { signal: controller.signal });
    if (event !== "close") target.addEventListener("close", finish(reject), { signal: controller.signal });
  });
}

async function gather(pc, description) {
  const first = new Promise((resolve) => {
    pc.onicecandidate = resolve;
    pc.onicegatheringstatechange = () => {
      if (pc.iceGatheringState === "complete") resolve();
    };
  });
  await pc.setLocalDescription(description);
  if (pc.iceGatheringState !== "complete" && !pc.localDescription.sdp.includes("a=candidate:")) {
    await first;
  }
  if (!pc.localDescription.sdp.includes("a=candidate:")) return null;
  return pc.localDescription;
}

async function transfer(tx, rx, size) {
  const hash = blake3.create();
  const started = performance.now();
  let count = 0;
  let peak = 0;
  let waits = 0;
  rx.binaryType = "arraybuffer";
  tx.bufferedAmountLowThreshold = 16384;
  const done = new Promise((resolve, reject) => {
    rx.onclose = reject;
    rx.onerror = reject;
    rx.onmessage = ({ data }) => {
      if (data === "end" && count === total) {
        resolve(bytesToHex(hash.digest()));
      } else if (data instanceof ArrayBuffer && data.byteLength > 0 &&
                 data.byteLength <= size && count + data.byteLength <= total) {
        count += data.byteLength;
        hash.update(new Uint8Array(data));
      } else {
        reject(new Error("unexpected test record"));
      }
    };
  });
  async function send() {
    for (let offset = 0; offset < total; offset += size) {
      const block = sample(offset, size);
      if (tx.bufferedAmount + block.length > high) {
        ++waits;
        await once(tx, "bufferedamountlow");
      }
      tx.send(block);
      peak = Math.max(peak, tx.bufferedAmount);
      if (tx.bufferedAmount >= high) {
        ++waits;
        await once(tx, "bufferedamountlow");
      }
    }
    if (tx.bufferedAmount + 3 > high) await once(tx, "bufferedamountlow");
    tx.send("end"); // A lab marker, never an application or file receipt.
    peak = Math.max(peak, tx.bufferedAmount);
  }
  try {
    const [digest] = await Promise.all([done, send()]);
    return { digest, count, peak, waits, elapsed: performance.now() - started };
  } finally {
    rx.onclose = rx.onerror = rx.onmessage = null;
  }
}

globalThis.transferStudy = transfer;

globalThis.channelStudy = async function () {
  if (!globalThis.RTCPeerConnection) return { status: "unavailable" };
  const local = new RTCPeerConnection({ iceServers: [] });
  const remote = new RTCPeerConnection({ iceServers: [] });
  const started = performance.now();
  const tx = local.createDataChannel("sample", { ordered: true });
  const incoming = once(remote, "datachannel");
  let stage = "offer";
  let rx;
  let timer;
  async function test() {
    const description = await local.createOffer();
    stage = "local-ice";
    const offer = await gather(local, description);
    if (!offer) return { status: "no-candidates" };
    stage = "answer";
    await remote.setRemoteDescription(offer);
    const answer = await gather(remote, await remote.createAnswer());
    if (!answer) return { status: "no-candidates" };
    stage = "open";
    await local.setRemoteDescription(answer);
    rx = (await incoming).channel;
    for (const channel of [tx, rx]) {
      if (channel.readyState !== "open") await once(channel, "open");
      if (!channel.ordered || channel.maxRetransmits != null || channel.maxPacketLifeTime != null) {
        throw new Error("unreliable channel");
      }
    }
    const setup = performance.now() - started;
    const size = Math.min(16384, local.sctp.maxMessageSize, remote.sctp.maxMessageSize);
    if (!(size >= 1024)) return { status: "message-cap" };
    stage = "forward";
    const forward = await transfer(tx, rx, size);
    stage = "reverse";
    const reverse = await transfer(rx, tx, size);
    stage = "close";
    const closed = Promise.all([once(tx, "close"), once(rx, "close")]);
    tx.close();
    await closed;
    return { status: "checked", setup, size, forward, reverse };
  }
  try {
    return await Promise.race([
      test(),
      new Promise((resolve) => {
        timer = setTimeout(() => resolve({ status: "timeout", stage, state: local.iceGatheringState }), 12000);
      }),
    ]);
  } finally {
    clearTimeout(timer);
    tx.close();
    rx?.close();
    local.close();
    remote.close();
  }
};
