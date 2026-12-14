// Turns what the page receives into a download of the browser. It gives on one
// piece each time the browser wants more. It answers nothing else.

const waiting = new Map();
/** What each page has running: how to make it fail. */
const running = new Map();
/** The peer says something every 10 s, or it is gone. */
const SILENCE_MS = 30_000;

addEventListener("install", () => skipWaiting());
addEventListener("activate", (event) => event.waitUntil(clients.claim()));

addEventListener("message", ({ data, source, ports: [port] }) => {
  if (data === "leaving") running.get(source.id)?.forEach((stop) => stop());
  // Any other message only keeps this worker awake.
  if (!data?.download) return;
  waiting.set(data.download, { ...data, port, page: source.id });
  data.ready.postMessage("ready");
});

addEventListener("fetch", (event) => {
  const start = new URL("download/", registration.scope).href;
  if (event.request.url.startsWith(start)) {
    event.respondWith(answer(event.request.url.slice(start.length)));
  }
});

function answer(id) {
  const file = waiting.get(id);
  waiting.delete(id);
  if (!file) return new Response("This download is over.", { status: 404 });
  const { port, page, name, size } = file;
  let given, silence, stop;
  const over = () => {
    clearTimeout(silence);
    running.get(page)?.delete(stop);
  };
  const body = new ReadableStream(
    {
      start(controller) {
        stop = () => {
          over();
          controller.error(new Error("the transfer stopped"));
          given?.();
        };
        if (!running.has(page)) running.set(page, new Set());
        running.get(page).add(stop);
        const listen = () => {
          clearTimeout(silence);
          silence = setTimeout(stop, SILENCE_MS);
        };
        listen();
        port.onmessage = ({ data }) => {
          listen();
          if (data === "abort") {
            stop();
            return;
          }
          if (data === "ping") {
            port.postMessage("pong");
            return;
          }
          if (data === "end") {
            over();
            controller.close();
          } else {
            controller.enqueue(data);
          }
          given?.();
        };
      },
      pull() {
        port.postMessage("more");
        return new Promise((resolve) => (given = resolve));
      },
      cancel() {
        over();
        port.postMessage("cancelled");
      },
    },
    { highWaterMark: 0 },
  );
  const quoted = encodeURIComponent(name).replace(/['()*]/g, (c) => `%${c.charCodeAt(0).toString(16)}`);
  const headers = {
    "content-type": "application/octet-stream",
    "content-disposition": `attachment; filename*=UTF-8''${quoted}`,
    "content-security-policy": "default-src 'none'; sandbox",
    "x-content-type-options": "nosniff",
    "cache-control": "no-store",
  };
  if (size !== null) headers["content-length"] = String(size);
  return new Response(body, { headers });
}
