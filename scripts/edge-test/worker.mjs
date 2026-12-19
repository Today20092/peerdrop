// Independent HTTPS control. Never accepts PeerDrop links or stores files.
const size = 1024 * 1024;
const headers = { "cache-control": "no-store, no-transform", "x-content-type-options": "nosniff" };

async function hash(bytes) {
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, "0")).join("");
}

export default {
  async fetch(request) {
    const { pathname, search } = new URL(request.url);
    if (search) return new Response(null, { status: 400 });
    if (request.method === "GET" && pathname === "/") {
      return new Response(page, { headers: { ...headers, "content-type": "text/html; charset=utf-8",
        "content-security-policy": "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'" } });
    }
    if (request.method === "GET" && pathname === "/sample") {
      const data = new Uint8Array(size);
      for (let i = 0; i < size; i += 65536) crypto.getRandomValues(data.subarray(i, i + 65536));
      return new Response(data, { headers: { ...headers, "content-type": "application/octet-stream",
        "x-sha256": await hash(data) } });
    }
    if (request.method === "POST" && pathname === "/verify") {
      if (request.headers.get("content-length") !== String(size) || request.headers.has("content-encoding")) {
        return new Response(null, { status: 413 });
      }
      const data = await request.arrayBuffer();
      if (data.byteLength !== size) return new Response(null, { status: 400 });
      return new Response(await hash(data), { headers });
    }
    return new Response(null, { status: 404 });
  }
};

const page = `<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>PeerDrop · HTTPS connection check</title>
<style>
body{font:1.1rem/1.55 system-ui;margin:10vh auto;padding:0 1.25rem;max-width:32rem;background:#f3f7f7;color:#102934}
h1{font-size:2rem;line-height:1.15}button{font:inherit;background:#075e55;color:white;border:0;border-radius:.5rem;padding:.8em 1.3em}
button:disabled{opacity:.7}output{display:block;margin-top:1.5em;font-weight:600;white-space:pre-line}
</style><main><h1>HTTPS connection check</h1>
<p>Download 1 MiB of random data from Cloudflare and send it back. Both directions are checked for corruption.</p>
<p>This measures your browser’s connection to Cloudflare. PeerDrop transfers follow a different path.</p>
<button>Run 2 MiB test</button><output aria-live="polite"></output></main>
<script>
const hash = ${hash.toString()};
const button = document.querySelector("button"), output = document.querySelector("output");
button.onclick = async () => {
  button.disabled = true;
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 60000);
  const signal = controller.signal;
  try {
    output.textContent = "Downloading…";
    const start = performance.now();
    const response = await fetch("/sample", { signal });
    if (!response.ok) throw Error();
    const data = await response.arrayBuffer();
    const down = performance.now() - start;
    if (data.byteLength !== 1048576) throw Error();
    const expected = await hash(data);
    if (response.headers.get("x-sha256") !== expected) throw Error();
    output.textContent = "Uploading…";
    const then = performance.now();
    const check = await fetch("/verify", { method:"POST", body:data, signal });
    if (!check.ok || await check.text() !== expected) throw Error();
    const up = performance.now() - then;
    output.textContent = "Both checks passed.\\nDownload: " + Math.round(down) + " ms\\nUpload: " + Math.round(up) + " ms";
  } catch {
    output.textContent = "Test incomplete. Check the connection and try again.";
  } finally {
    clearTimeout(timer);
    button.disabled = false;
  }
};
</script></html>`;
