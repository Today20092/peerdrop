// The page's side of the trial: the person's switch, and the browser's WebRTC.

import { description, gathered } from "./rtc/signal.js";

/** The other device's details were checked in `signal.rs` before they come here. */
const told = (kind, details) => description({ kind, ...JSON.parse(details) });

const TEXT =
  "The other device then sees this device’s network address, before either of you accepts a file. " +
  "Both devices must switch this on. If there is no direct way, the transfer fails and does not use the relay.";

export function begin(port, route) {
  const made = new Map();

  const can = {
    async make({ id, offer }) {
      // No server of any kind: only this device's own addresses.
      const pc = new RTCPeerConnection({ iceServers: [] });
      made.set(id, pc);
      const channel = pc.createDataChannel("peerdrop", { negotiated: true, id: 0, ordered: false, maxRetransmits: 0 });
      port.postMessage({ id, channel }, [channel]); // at once: a used channel cannot move
      pc.onconnectionstatechange = () => pc.connectionState === "failed" && port.postMessage({ gone: id });
      if (offer !== undefined) await pc.setRemoteDescription(told("offer", offer));
      return JSON.stringify(await gathered(pc));
    },
    answer: ({ id, answer }) => made.get(id).setRemoteDescription(told("answer", answer)),
    close({ id }) {
      const pc = made.get(id);
      made.delete(id);
      setTimeout(() => pc?.close(), 500); // after the last packets
    },
  };
  const { row, box, note } = control();

  port.onmessage = async ({ data }) => {
    if ("switched" in data) {
      box.checked = data.switched;
      note.textContent = data.wrong ?? (data.switched ? "Direct connections are on." : "");
      return;
    }
    try {
      const done = await can[data.do](data);
      if (data.n) port.postMessage({ n: data.n, done });
    } catch (error) {
      if (data.n) port.postMessage({ n: data.n, wrong: error.message });
    }
  };
  box.onchange = () => port.postMessage({ switch: box.checked, route });
  document.getElementById("trial")?.remove(); // of a start before this one
  document.getElementById("ready").prepend(row);
}

function control() {
  const row = Object.assign(document.createElement("section"), { id: "trial" });
  const box = Object.assign(document.createElement("input"), { type: "checkbox", id: "trial-direct" });
  const label = Object.assign(document.createElement("label"), { htmlFor: box.id, textContent: " Connect directly (trial)" });
  const about = Object.assign(document.createElement("p"), { id: "trial-about", className: "soft", textContent: TEXT });
  const note = Object.assign(document.createElement("p"), { id: "trial-note" });
  note.setAttribute("role", "status");
  box.setAttribute("aria-describedby", about.id);
  row.append(box, label, about, note);
  return { row, box, note };
}
