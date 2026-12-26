// What the person sees and does. The peer itself runs in `worker.js`.
//
// Parameters of the address, only for tests: `relay`, `storage=downloads` to
// use no storage, `receive=no` to take nothing, and `max`, a limit in bytes.
// The page reads them only when a test harness set `peerdropTest` before it
// loaded: no address can switch them on, also not one on `localhost`.

const $ = (id) => document.getElementById(id);
const asked = new URLSearchParams(globalThis.peerdropTest === true ? location.search : "");
const KEY = "peerdrop-key";
const AWAKE_MS = 10_000;
/** A longer list does not help to decide. */
const MOST_SHOWN = 200;

let worker;
let calls = new Map();
let next = 0;
let durable = false;
/** The registration of `sw.js`, if this page uses downloads. */
let downloader;
const transfers = new Map();

/** Tells the worker to do something: see `can` there. */
export function call(what, more = {}) {
  return new Promise((resolve, reject) => {
    next += 1;
    calls.set(next, { resolve, reject });
    worker.postMessage({ id: next, do: what, ...more });
  });
}

function make(tag, text, more = {}) {
  const made = document.createElement(tag);
  if (text) made.textContent = text;
  return Object.assign(made, more);
}

function bytes(size) {
  if (size === null || size === undefined) return "size unknown";
  const units = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte"];
  let unit = 0;
  for (; size >= 1000 && unit < units.length - 1; unit += 1) size /= 1000;
  const style = { style: "unit", unit: units[unit], unitDisplay: unit ? "short" : "long" };
  return new Intl.NumberFormat("en", { ...style, maximumFractionDigits: unit > 1 ? 1 : 0 }).format(size);
}

const count = (n) => (n === 1 ? "1 file" : `${n} files`);

function say(text) {
  $("status").textContent = text;
}

/** Where files go and what a stop costs, which a person knows before they accept. */
const keeps = () =>
  durable
    ? "Files are kept only in this browser. Download the ones that you want to keep. If the transfer stops, the sender can send again, and only the missing parts are transferred."
    : "Files go to your downloads. This page cannot see whether they are saved there. If the transfer stops, it starts again from the beginning.";

/** For tests, which listen to `window`. */
function report(detail) {
  window.dispatchEvent(new CustomEvent("peerdrop", { detail }));
}

// --- Offers ---

function ask({ question, operation, sender, fingerprint, items }) {
  const card = make("li", "", { id: `question-${question}` });
  const name = sender?.device_name;
  const title = make("h2", `${name ? `“${name}”` : "Someone"} wants to send you ${count(items.length)}`, {
    id: `question-${question}-title`,
  });
  card.setAttribute("aria-labelledby", title.id);
  // The key that the connection proved, apart from the name that anybody can choose.
  const key = make("p", fingerprint ? `Sender fingerprint: ${fingerprint}.` : "Sender fingerprint unavailable.", {
    id: `question-${question}-key`,
  });
  const limits = make("p", keeps(), { id: `question-${question}-keeps`, className: "soft" });
  const list = make("ul");
  const picks = items.slice(0, MOST_SHOWN).map((item) => {
    const pick = make("input", "", { type: "checkbox", checked: true, value: item.id });
    const label = make("label", "", { className: "pick" });
    label.append(pick, make("span", `${item.path} (${bytes(item.size)})`));
    const row = make("li");
    row.append(label);
    list.append(row);
    return pick;
  });
  const decide = (accept) => {
    const left = new Set(picks.filter((pick) => !pick.checked).map((pick) => pick.value));
    const ids = left.size ? items.map((item) => item.id).filter((id) => !left.has(id)) : undefined;
    const some = accept && ids?.length !== 0;
    // Asks the browser not to delete files on its own. It may say no, and a
    // private window deletes them when it closes whatever it said (v2 §6.8).
    if (some && durable) navigator.storage.persist?.().then((kept) => ($("not-kept").hidden = kept));
    card.remove();
    if (some) transfer(operation, name ? `From “${name}”` : "From someone without a name", key);
    say(some ? "Receiving…" : "Declined.");
    // The button that had the focus is gone.
    $(some ? "transfers-title" : "receive").focus();
    call("answer", { question, accept: some, ids });
  };
  const row = make("div", "", { className: "row" });
  const button = (word, more) => {
    const made = make("button", word, { type: "button", ...more });
    // Heard also by a person who goes straight to the button.
    made.setAttribute("aria-describedby", `${key.id} ${limits.id}`);
    return made;
  };
  row.append(
    button("Receive", { className: "main", onclick: () => decide(true) }),
    button("Decline", { onclick: () => decide(false) }),
  );
  card.append(title, key);
  if (name) card.append(make("p", "The sender chose this name. Nobody checked it.", { className: "soft" }));
  card.append(list);
  if (items.length > MOST_SHOWN) card.append(make("p", `And ${count(items.length - MOST_SHOWN)} more.`));
  card.append(limits, row);
  $("questions").append(card);
  say(`${title.textContent}.`);
}

// --- Transfers ---

function transfer(delivery, title, senderKey) {
  transfers.get(delivery)?.row.remove();
  const row = make("li");
  const bar = make("progress", "", { max: 1 });
  bar.setAttribute("aria-label", title);
  const state = make("p", "Waiting…", { className: "soft" });
  const stop = make("button", "Cancel", { type: "button", onclick: () => call("cancel", { delivery }) });
  row.append(make("div", title));
  if (senderKey) {
    row.append(senderKey);
    stop.setAttribute("aria-describedby", senderKey.id);
  }
  row.append(bar, state, stop);
  $("running").prepend(row);
  $("transfers").hidden = false;
  transfers.set(delivery, { row, bar, state, stop, title });
}

const isRunning = () => transfers.size > 0;

function progress({ delivery, operation, state, done, total }) {
  const shown = transfers.get(operation ?? delivery);
  if (!shown) return;
  if (state === "offered") shown.state.textContent = "Waiting for the other person to accept…";
  if (state === "all_sent") shown.state.textContent = "Waiting until the other device has everything…";
  if (done === undefined) return;
  if (total == null) {
    shown.bar.removeAttribute("value");
    shown.state.textContent = `${bytes(done)} received so far`;
    return;
  }
  shown.bar.value = total ? done / total : 1;
  shown.state.textContent = `${bytes(done)} of ${bytes(total)}`;
}

const WHY = {
  storage_full: "there is not enough room",
  hash_mismatch: "it arrived damaged",
  not_saved: "this browser could not save it",
};

/** `good`: what to say of the files that arrived. */
function over(delivery, good, bad) {
  const shown = transfers.get(delivery);
  if (!shown) return;
  transfers.delete(delivery);
  if (shown.stop === document.activeElement) $("transfers-title").focus();
  shown.bar.remove();
  shown.stop.remove();
  shown.state.textContent = [good, ...bad].filter(Boolean).join(" ") || "Nothing was transferred.";
  shown.state.className = bad.length ? "bad" : "soft";
  say(`${shown.title}: ${shown.state.textContent}`);
}

function received({ operation, items, cancelled, error }) {
  const good = items.filter((item) => ["saved", "received"].includes(item.status)).length;
  const bad = items
    .filter((item) => item.status === "failed")
    .map((item) => `${item.path} failed: ${WHY[item.reason] ?? "ask the sender to try again"}.`);
  if (cancelled) bad.push("The transfer was cancelled.");
  else if (error) bad.push("The connection was lost. Ask the sender to send again.");
  const handed = `${count(good)} went to your downloads. Check there that they are complete.`;
  over(operation, good && (durable ? `${count(good)} saved.` : handed), bad);
}

function ended({ delivery, items, declined, cancelled, error }) {
  const ends = (end) => items.filter((item) => item.end === end).length;
  const [saved, taken, unsure] = [ends("saved"), ends("received"), ends("unconfirmed")];
  const bad = items.filter((item) => item.end.startsWith("failed")).map((item) => `${item.path} failed.`);
  if (declined) bad.push("The other device declined.");
  else if (cancelled) bad.push("The transfer was cancelled.");
  else if (error) bad.push("The connection failed. Check the link, and that PeerDrop is open on the other device.");
  if (unsure) bad.push(`${count(unsure)} may have arrived. Ask the other person.`);
  const good = [
    saved && `${count(saved)} delivered.`,
    // The other device can't see whether a download was saved (v2 §6.8).
    taken && `${count(taken)} received. The other person should check their downloads.`,
  ];
  over(delivery, good.filter(Boolean).join(" "), bad);
}

// --- Files ---

const rows = new Map();

/** Leaves the rows that stay alone: the person may be at one of them. */
function showFiles(files) {
  $("saved").hidden = !files.length;
  const names = new Set(files.map((file) => file.name));
  for (const [name, row] of rows) {
    if (names.has(name)) continue;
    row.remove();
    rows.delete(name);
  }
  for (const file of files.filter((file) => !rows.has(file.name))) {
    const button = (word, onclick) => {
      const made = make("button", word, { type: "button", onclick });
      made.setAttribute("aria-label", `${word} ${file.path}`);
      return made;
    };
    const actions = make("div", "", { className: "row" });
    if (!file.folder) actions.append(button("Download", () => download(file)));
    actions.append(button("Remove", () => remove(file)));
    const row = make("li");
    row.append(make("div", `${file.path} (${file.folder ? "folder" : bytes(file.size)})`), actions);
    rows.set(file.name, row);
    $("files").append(row);
  }
}

async function remove({ name, path }) {
  if (!confirm(`Remove ${path} from this browser? You can't undo this.`)) return;
  try {
    showFiles(await call("remove", { name }));
    say(`${path} was removed.`);
    $("saved-title").focus();
  } catch {
    say(`${path} was not removed. Try again.`);
  }
}

async function download({ name, path }) {
  try {
    const url = URL.createObjectURL(await call("file", { name }));
    make("a", "", { href: url, download: path.split("/").pop() }).click();
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  } catch {
    say(`${path} can't be read any more.`);
  }
}

/** Gives a file to the service worker, and lets the browser download it there. */
async function handOver({ name, size }, port) {
  const id = crypto.randomUUID();
  const { port1, port2 } = new MessageChannel();
  const heard = new Promise((resolve) => (port1.onmessage = resolve));
  downloader.active.postMessage({ download: id, name, size, ready: port2 }, [port, port2]);
  await heard;
  const frame = make("iframe", "", { hidden: true, src: `download/${id}` });
  document.body.append(frame);
  // By then the browser has taken the download over.
  setTimeout(() => frame.remove(), 60_000);
}

// The browser ends a service worker that nobody speaks to.
setInterval(() => {
  if (isRunning()) downloader?.active.postMessage("awake");
}, AWAKE_MS);

// --- Start ---

function hear({ data }) {
  if (data.id) {
    const { resolve, reject } = calls.get(data.id);
    calls.delete(data.id);
    if ("wrong" in data) reject(Object.assign(new Error(data.wrong), { inUse: data.inUse }));
    else resolve(data.done);
    return;
  }
  const { port, ...said } = data;
  if (said.event === "asked") ask(said);
  if (said.event === "gone") {
    const card = $(`question-${said.question}`);
    if (card?.contains(document.activeElement)) $("receive").focus();
    card?.remove();
    over(said.operation, "", ["The sender withdrew the offer."]);
  }
  if (said.event === "interrupted") over(said.operation, "", ["The transfer could not start."]);
  if (said.event === "progress") progress(said);
  if (said.event === "received") received(said);
  if (said.event === "ended") ended(said);
  if (said.event === "files") showFiles(said.files);
  if (said.event === "download") handOver(said.download, port);
  if (said.event === "storage_lost") lost();
  report(said);
}

async function start() {
  $("again").hidden = true;
  $("ready").hidden = true;
  say("Starting…");
  worker?.terminate();
  calls = new Map();
  $("questions").replaceChildren();
  worker = new Worker("worker.js", { type: "module" });
  worker.onmessage = hear;
  try {
    const broken = new Promise((_, reject) => {
      worker.onerror = () => reject(new Error("the worker did not start"));
    });
    const settings = {
      relay: asked.get("relay") ?? undefined,
      name: "Web browser",
      open: asked.get("receive") !== "no",
      downloads: asked.get("storage") === "downloads",
      maxBytes: asked.has("max") ? Number(asked.get("max")) : undefined,
      key: sessionStorage.getItem(KEY) ?? undefined,
    };
    const started = await Promise.race([call("start", settings), broken]);
    durable = started.durable;
    if (!durable) {
      sessionStorage.setItem(KEY, started.key);
      await navigator.serviceWorker.register("sw.js");
      // This page itself may be without it, as after a forced reload.
      downloader = await navigator.serviceWorker.ready;
    }
    showFiles(started.files);
    $("mode").textContent = keeps();
    $("link").value = await call("link");
    $("ready").hidden = false;
    say("Ready to receive.");
    report({ event: "ready", durable });
  } catch (error) {
    say(
      error.inUse
        ? "PeerDrop is open in another tab. Use that tab, or close it and try again."
        : "PeerDrop can't start. Check your connection. An old browser or a private window may not be able to do this.",
    );
    $("again").hidden = false;
    report({ event: "stopped", inUse: Boolean(error.inUse), wrong: error.message });
  }
}

/** The person deleted the data of this site, or the browser did. */
async function lost() {
  for (const delivery of transfers.keys()) over(delivery, "", ["The browser deleted the files of this page."]);
  transfers.clear();
  await start();
  if (!$("ready").hidden) say("The browser deleted the files of this page. It is ready to receive again.");
}

$("again").onclick = start;
$("copy").onclick = async () => {
  try {
    await navigator.clipboard.writeText($("link").value);
    $("copied").textContent = "Copied.";
  } catch {
    $("link").select();
    $("copied").textContent = "Your browser did not allow copying. Copy the selected link yourself.";
  }
};
$("send").onsubmit = async (event) => {
  event.preventDefault();
  const files = [...$("chosen").files].map((file) => ({ path: file.name, file }));
  const delivery = crypto.randomUUID();
  $("to-wrong").textContent = "";
  $("to").removeAttribute("aria-invalid");
  transfer(delivery, `Sending ${count(files.length)}`);
  try {
    await call("send", { link: $("to").value.trim(), files, delivery, named: true });
  } catch {
    transfers.get(delivery).row.remove();
    transfers.delete(delivery);
    $("transfers").hidden = !$("running").childElementCount;
    $("to").setAttribute("aria-invalid", "true");
    $("to-wrong").textContent = "This is not a PeerDrop link. Copy the whole link of the receiver.";
    $("to").focus();
  }
};
// Else the browser waits for the rest of a download that nobody sends.
addEventListener("pagehide", () => downloader?.active.postMessage("leaving"));
addEventListener("beforeunload", (event) => {
  if (isRunning()) event.preventDefault();
});
start();
