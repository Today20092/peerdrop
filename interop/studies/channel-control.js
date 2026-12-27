// Exercise transferStudy offline. This is a model of the queue, never a WebRTC result.
async (interrupt) => {
  const { port1, port2 } = new MessageChannel();
  const tx = new EventTarget();
  const rx = {};
  tx.bufferedAmount = 0;
  tx.send = (block) => {
    const end = typeof block === "string";
    tx.bufferedAmount += end ? 3 : block.byteLength;
    if (tx.bufferedAmount > 65536) throw new Error("queue overflow");
    if (end) port1.postMessage(block);
    else port1.postMessage(block.buffer, [block.buffer]);
  };
  port2.onmessage = (event) => {
    if (interrupt) {
      tx.dispatchEvent(new Event("close"));
      return;
    }
    const previous = tx.bufferedAmount;
    tx.bufferedAmount -= event.data === "end" ? 3 : event.data.byteLength;
    rx.onmessage(event);
    if (previous > tx.bufferedAmountLowThreshold && tx.bufferedAmount <= tx.bufferedAmountLowThreshold) {
      tx.dispatchEvent(new Event("bufferedamountlow"));
    }
  };
  let timer;
  try {
    const deadline = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("queue stalled")), 5000);
    });
    return await Promise.race([transferStudy(tx, rx, 16384), deadline]);
  } catch (event) {
    if (interrupt && event.type === "close" && rx.onmessage === null) return "interrupted";
    throw event;
  } finally {
    clearTimeout(timer);
    port1.close();
    port2.close();
  }
}
