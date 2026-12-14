// Turns what the page receives into a download of the browser. It gives on one
// piece each time the browser wants more. It answers nothing else.

const waiting = new Map();

addEventListener("install", () => skipWaiting());
addEventListener("activate", (event) => event.waitUntil(clients.claim()));

addEventListener("message", ({ data, ports: [port] }) => {
  // Any other message only keeps this worker awake.
  if (!data?.download) return;
  waiting.set(data.download, { ...data, port });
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
  const { port, name, size } = file;
  let given;
  const body = new ReadableStream(
    {
      start(controller) {
        port.onmessage = ({ data }) => {
          if (data === "ping") {
            port.postMessage("pong");
            return;
          }
          if (data === "end") controller.close();
          else if (data === "abort") controller.error(new Error("the transfer stopped"));
          else controller.enqueue(data);
          given?.();
        };
      },
      pull() {
        port.postMessage("more");
        return new Promise((resolve) => (given = resolve));
      },
      cancel() {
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
