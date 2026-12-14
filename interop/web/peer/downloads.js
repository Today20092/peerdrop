// The store of a browser that keeps no files for this page, as in some private
// windows. Each file goes straight to the browser's downloads, through the
// service worker in `sw.js`. Only one piece of a file is on its way at a time,
// so a large file is never in memory. Nobody hears how the download ends on
// disk, and nothing is left after a reload.

const PING_MS = 10_000;

class Download {
  #port;
  #asked;
  #ask;
  #fail;
  #failed;
  #over = false;
  #timer;

  constructor(port) {
    this.#port = port;
    this.#failed = new Promise((_, reject) => (this.#fail = reject));
    this.#failed.catch(() => {});
    this.#wait();
    let heard = Date.now();
    port.onmessage = ({ data }) => {
      heard = Date.now();
      if (data === "more") this.#ask();
      if (data === "cancelled") this.#end(new Error("the download was cancelled"));
    };
    // The browser may end the service worker, and then nobody answers.
    this.#timer = setInterval(() => {
      if (Date.now() - heard > 3 * PING_MS) this.#end(new Error("the download stopped"));
      else port.postMessage("ping");
    }, PING_MS);
  }

  #wait() {
    this.#asked = new Promise((resolve) => (this.#ask = resolve));
  }

  #end(error) {
    clearInterval(this.#timer);
    this.#over = true;
    this.#fail(error);
  }

  /** Waits until the browser wants more. */
  async write(bytes) {
    await Promise.race([this.#failed, this.#asked]);
    this.#wait();
    this.#port.postMessage(bytes, [bytes.buffer]);
  }

  async close() {
    // It asks for more once it took the last piece.
    await Promise.race([this.#failed, this.#asked]);
    this.#port.postMessage("end");
    this.#end(new Error("the download is over"));
  }

  /** The browser shows a failed download, and not a shorter file. */
  abort() {
    if (this.#over) return;
    this.#port.postMessage("abort");
    this.#end(new Error("the transfer stopped"));
  }
}

export class Downloads {
  durable = false;
  #show;

  /** `show` gives a download to the page, which alone can start it. */
  constructor(show) {
    this.#show = show;
  }

  async download(about) {
    const { path, size } = JSON.parse(about);
    const { port1, port2 } = new MessageChannel();
    const download = new Download(port1);
    this.#show({ name: path.split("/").pop(), size }, port2);
    return download;
  }

  files() {
    return [];
  }

  async unfinished() {
    return { files: 0, bytes: 0 };
  }
}
