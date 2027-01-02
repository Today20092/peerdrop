// The worker's side of the trial: what `crates/peerdrop-web/src/trial` calls. Only the
// page can make an RTCPeerConnection, so it makes the channel and hands it over here.

/** Bytes that the browser may hold before the sender has to wait. */
const FULL = 256 * 1024;

/** Gives the engine its bridge, and the page the port for `trial.js`. */
export function begin(Peer) {
  const { port1: port, port2 } = new MessageChannel();
  const channels = new Map(); // id -> promise of the channel, as the page sends it
  const waiting = new Map();
  let next = 0;
  const arrival = (id) => {
    if (!channels.has(id)) channels.set(id, Promise.withResolvers());
    return channels.get(id);
  };
  const ask = (what, more) =>
    new Promise((resolve, reject) => {
      waiting.set(++next, { resolve, reject });
      port.postMessage({ n: next, do: what, ...more });
    });
  const live = new Map();

  port.onmessage = ({ data }) => {
    if ("switch" in data) {
      try {
        Peer.trial_switch(data.switch, data.route);
        port.postMessage({ switched: data.switch });
      } catch (error) {
        port.postMessage({ switched: false, wrong: error.message });
      }
    } else if (data.channel) arrival(data.id).resolve(data.channel);
    else if ("gone" in data) live.get(data.gone)?.gone();
    else {
      const { resolve, reject } = waiting.get(data.n);
      waiting.delete(data.n);
      if ("wrong" in data) reject(new Error(data.wrong));
      else resolve(data.done);
    }
  };

  Peer.trial({
    make: (id, offer) => ask("make", { id, offer }),
    async open(id, answer, packet, gone) {
      const channel = await arrival(id).promise;
      channel.binaryType = "arraybuffer";
      channel.bufferedAmountLowThreshold = FULL / 2;
      live.set(id, { channel, gone });
      const opened = new Promise((resolve, reject) => {
        if (channel.readyState === "open") resolve();
        channel.onopen = resolve;
        channel.onclose = () => {
          reject(new Error("closed"));
          live.get(id)?.gone();
        };
      });
      channel.onmessage = ({ data }) => data instanceof ArrayBuffer && packet(new Uint8Array(data));
      if (answer !== undefined) await ask("answer", { id, answer });
      await opened;
    },
    send(id, packet) {
      const { channel } = live.get(id);
      channel.send(packet);
      return channel.bufferedAmount < FULL;
    },
    room: (id) =>
      new Promise((resolve) => {
        const channel = live.get(id)?.channel;
        if (!channel || channel.readyState !== "open" || channel.bufferedAmount <= FULL / 2) return resolve();
        channel.onbufferedamountlow = resolve;
        channel.addEventListener("close", resolve, { once: true });
      }),
    close(id) {
      const channel = live.get(id)?.channel;
      live.delete(id); // first: nothing calls the engine from here on
      if (channel) channel.onmessage = null;
      channel?.close();
      channels.delete(id);
      port.postMessage({ do: "close", id });
    },
  });
  postMessage({ event: "trial", port: port2 }, [port2]);
}
