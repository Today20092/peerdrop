import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import worker from "./worker.mjs";

const call = (path, options) => worker.fetch(new Request("https://test.invalid" + path, options));

test("a full HTTPS control transfer verifies both ways", async () => {
  const response = await call("/sample");
  assert.match(response.headers.get("cache-control"), /no-store/);
  const body = await response.arrayBuffer();
  assert.equal(body.byteLength, 1048576);
  const expected = createHash("sha256").update(new Uint8Array(body)).digest("hex");
  assert.equal(response.headers.get("x-sha256"), expected);
  const verify = await call("/verify", { method: "POST", body, headers: { "content-length": String(body.byteLength) } });
  assert.equal(await verify.text(), expected);
});

test("reject unknown routes, sizes, compression and query parameters", async () => {
  assert.equal((await call("/other")).status, 404);
  assert.equal((await call("/sample?size=500")).status, 400);
  for (const headers of [{}, {"content-length":"1048577"}, {"content-length":"1048576","content-encoding":"gzip"}]) {
    assert.equal((await call("/verify", {method:"POST", headers})).status, 413);
  }
});
