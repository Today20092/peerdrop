import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const script = readFileSync(new URL("./web/join.js", import.meta.url), "utf8");
const sample = readFileSync(process.env.GUEST_SAMPLE);

async function simulate(end, content = sample, link = "peerdrop://v2/fixture?m=push#pdt_dummy") {
  const input = { files: [new File([link], "test.invite")] };
  const output = {}, button = {}, sent = [], requests = [];
  let stopped = false;
  class Worker {
    postMessage(message) {
      sent.push(message);
      if (message.do === "start") this.onmessage({ data: { id: 1, done: {} } });
      else this.onmessage({ data: { event: "ended", delivery: message.delivery,
        items: [{ path: "sample.bin", end }] } });
    }
    terminate() { stopped = true; }
  }
  runInNewContext(script, {
    document: { querySelector: name => ({ input, button, output })[name] },
    crypto, Worker, File, performance, setTimeout, clearTimeout,
    fetch: async url => { requests.push(url); return new Response(content); },
  });
  input.onchange();
  await button.onclick();
  assert.equal(output.textContent.includes(link), false);
  return { sent, requests, stopped, message: output.textContent };
}

test("only the generated file is sent and a saved receipt is required", async () => {
  const { sent, requests, stopped, message } = await simulate("saved");
  assert.deepEqual(requests, ["./sample.bin"]);
  assert.equal(sent[0].open, false);
  assert.equal(sent[1].files.length, 1);
  assert.deepEqual(Buffer.from(await sent[1].files[0].file.arrayBuffer()), sample);
  assert.equal(stopped, true);
  assert.match(message, /Receipt confirmed/);
  assert.match((await simulate("unconfirmed")).message, /incomplete/);
});

test("bad invitations and modified samples never start the peer", async () => {
  assert.equal((await simulate("saved", sample, "invalid")).requests.length, 0);
  assert.equal((await simulate("saved", Buffer.alloc(sample.length))).sent.length, 0);
});
