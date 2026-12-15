// Storage of the page's own: files in the browser's private file system, which
// a worker can change in place. It holds what arrived, whole or in parts, and a
// log with the state of the peer. `src/store.rs` of `peerdrop-web` uses it, and
// `downloads.js` is the other store.

const FOLDER = "peerdrop-";
const LOGS = ["state-0.log", "state-1.log"];
/** A part that nobody went on with for so long will not be finished. */
const PART_AGE_MS = 7 * 24 * 60 * 60 * 1000;
/** Another page may hold the files for a moment, such as this one before a reload. */
const LOCK_WAIT_MS = 5000;
const SLACK = 1 << 20;

// Match the desktop peer's canonical comparison, including final sigma and ß.
const fold = (name) => name.normalize("NFD").toUpperCase().toLowerCase().normalize("NFD");

export function freePath(path, files) {
  const leaves = new Set();
  const taken = new Set();
  for (const file of files) {
    const key = fold(file.path);
    if (!file.folder) leaves.add(key);
    taken.add(key);
    for (let i = key.indexOf("/"); i >= 0; i = key.indexOf("/", i + 1)) taken.add(key.slice(0, i));
  }
  const parts = path.split("/");
  let prefix = "";
  for (const [i, part] of parts.entries()) {
    const last = i === parts.length - 1;
    const busy = last ? taken : leaves;
    const dot = last ? part.lastIndexOf(".") : -1;
    const stem = dot > 0 ? part.slice(0, dot) : part;
    const suffix = part.slice(stem.length);
    let name = part;
    for (let n = 2; busy.has(fold(prefix + name)); n += 1) name = `${stem} (${n})${suffix}`;
    prefix += name + (last ? "" : "/");
  }
  return prefix;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export class InUse extends Error {}

/** Opens a file for changes. Nobody else can, until it is closed. */
async function lock(file) {
  for (const end = Date.now() + LOCK_WAIT_MS; ; await sleep(100)) {
    try {
      return await file.createSyncAccessHandle();
    } catch (error) {
      if (error.name !== "NoModificationAllowedError") throw error;
      if (Date.now() > end) throw new InUse("the files are open in another tab");
    }
  }
}

function writeAll(handle, bytes, at) {
  if (handle.write(bytes, { at }) !== bytes.length) {
    throw new DOMException("a part was not written", "QuotaExceededError");
  }
}

/** Throws unless this browser keeps what a worker writes in place. */
async function probe(folder) {
  const name = "probe";
  const handle = await lock(await folder.getFileHandle(name, { create: true }));
  try {
    const sent = encoder.encode("peerdrop");
    const back = new Uint8Array(sent.length);
    handle.truncate(0);
    writeAll(handle, sent, 0);
    handle.flush();
    handle.read(back, { at: 0 });
    if (decoder.decode(back) !== "peerdrop") throw new Error("the browser did not keep a file");
  } finally {
    handle.close();
  }
  await folder.removeEntry(name);
}

/** The one folder of this site, or a new one. Chromium never unlocks the files
 * that were open when their site's data was deleted, so each has a new name. */
async function folder() {
  const root = await navigator.storage.getDirectory();
  for await (const [name, one] of root.entries()) if (name.startsWith(FOLDER)) return one;
  return root.getDirectoryHandle(FOLDER + Date.now(), { create: true });
}

/** What a page needs to know when it starts again: a list of changes, one per
 * line. A crash can only tear the last line. When the list is long, a copy
 * without the old changes goes into the other log. */
class Log {
  values = new Map();
  files = new Map();
  #logs;
  #now = 0;
  #age = 0;
  #end = 0;
  #copied = 0;

  constructor(logs) {
    this.#logs = logs;
    const read = logs.map((log) => {
      const bytes = new Uint8Array(log.getSize());
      log.read(bytes, { at: 0 });
      const whole = bytes.subarray(0, bytes.lastIndexOf(10) + 1);
      const lines = decoder.decode(whole).split("\n").flatMap((line) => {
        try {
          return [JSON.parse(line)];
        } catch {
          return [];
        }
      });
      // A copy that a crash cut short has no such line.
      const age = lines.find((line) => line.whole)?.whole ?? 0;
      return { lines, end: whole.length, age };
    });
    this.#now = read[0].age >= read[1].age ? 0 : 1;
    const { lines, end, age } = read[this.#now];
    if (!age) {
      this.#copy();
      return;
    }
    for (const line of lines) this.#apply(line);
    this.#age = age;
    this.#end = end;
    this.#copied = end;
  }

  #apply({ set, add, del, file, to }) {
    if (set !== undefined) this.values.set(set, to);
    if (add !== undefined) this.values.set(add, `${this.values.get(add) ?? ""}\n${to}`);
    if (del !== undefined) this.values.delete(del);
    if (file !== undefined && to) this.files.set(file, to);
    if (file !== undefined && !to) this.files.delete(file);
  }

  #copy() {
    const lines = [...this.values].map(([set, to]) => ({ set, to }));
    lines.push(...[...this.files].map(([file, to]) => ({ file, to })), { whole: this.#age + 1 });
    const bytes = encoder.encode(lines.map((line) => JSON.stringify(line) + "\n").join(""));
    const other = 1 - this.#now;
    this.#logs[other].truncate(0);
    writeAll(this.#logs[other], bytes, 0);
    this.#logs[other].flush();
    this.#now = other;
    this.#age += 1;
    this.#end = bytes.length;
    this.#copied = bytes.length;
  }

  /** On disk when this returns. */
  change(line) {
    const bytes = encoder.encode(JSON.stringify(line) + "\n");
    const log = this.#logs[this.#now];
    try {
      writeAll(log, bytes, this.#end);
      log.flush();
    } catch (error) {
      try {
        log.truncate(this.#end);
      } catch {}
      throw error;
    }
    this.#end += bytes.length;
    this.#apply(line);
    if (this.#end > 2 * this.#copied + SLACK) {
      try {
        this.#copy();
      } catch {} // No room for a copy. The long list is still good.
    }
  }
}

/** One file that may be open several times: the browser opens it only once. */
class Part {
  #open;
  #done = false;

  constructor(open) {
    this.#open = open;
    open.count += 1;
  }

  size() {
    return this.#open.handle.getSize();
  }

  read(at, length) {
    const bytes = new Uint8Array(Math.min(length, Math.max(0, this.size() - at)));
    return bytes.subarray(0, this.#open.handle.read(bytes, { at }));
  }

  write(at, bytes) {
    writeAll(this.#open.handle, bytes, at);
  }

  truncate(length) {
    this.#open.handle.truncate(length);
  }

  flush() {
    this.#open.handle.flush();
  }

  close() {
    if (this.#done) return;
    this.#done = true;
    this.#open.count -= 1;
    if (!this.#open.count) this.#open.shut();
  }
}

export class Opfs {
  durable = true;
  #folder;
  #log;
  #open = new Map();
  #lost;
  #kept;
  #gone = false;

  /** `lost` is called if the browser takes the storage away, and `kept` with
   * each file that is whole. */
  static async start(lost, kept) {
    const store = new Opfs();
    const logs = [];
    try {
      // So that two tabs that start at once do not make two folders.
      await navigator.locks.request(FOLDER, async () => {
        store.#folder = await folder();
        for (const name of LOGS) {
          logs.push(await lock(await store.#folder.getFileHandle(name, { create: true })));
        }
      });
      await probe(store.#folder);
      store.#log = new Log(logs);
      store.#lost = lost;
      store.#kept = kept;
      await store.#tidy();
      return store;
    } catch (error) {
      for (const log of logs) log.close();
      throw error;
    }
  }

  async #names() {
    const names = [];
    for await (const name of this.#folder.keys()) if (!LOGS.includes(name)) names.push(name);
    return names;
  }

  async #tidy() {
    const names = await this.#names();
    for (const name of names.filter((name) => !this.#log.files.has(name))) {
      const { lastModified } = await this.file(name);
      if (Date.now() - lastModified > PART_AGE_MS) await this.#folder.removeEntry(name);
    }
    for (const [name, about] of this.#log.files) {
      if (!about.folder && !names.includes(name)) this.#log.change({ file: name });
    }
  }

  #failed(error) {
    if (error.name !== "QuotaExceededError") this.#check();
    throw error;
  }

  #change(line) {
    try {
      this.#log.change(line);
    } catch (error) {
      this.#failed(error);
    }
  }

  /** Looks whether the browser still has the files of this page. */
  async #check() {
    try {
      const root = await navigator.storage.getDirectory();
      const folder = await root.getDirectoryHandle(this.#folder.name);
      for (const name of LOGS) await folder.getFileHandle(name);
    } catch {
      if (this.#gone) return;
      this.#gone = true;
      this.#lost();
    }
  }

  // --- The state of the peer ---

  load(key) {
    return this.#log.values.get(key);
  }

  save(key, to) {
    this.#change({ set: key, to });
  }

  append(key, to) {
    this.#change({ add: key, to });
  }

  remove(key) {
    if (this.#log.values.has(key)) this.#change({ del: key });
  }

  list(prefix) {
    return [...this.#log.values.keys()].filter((key) => key.startsWith(prefix));
  }

  // --- Parts of files ---

  async room() {
    const { quota, usage } = await navigator.storage.estimate();
    return quota === undefined ? undefined : Math.max(0, quota - usage);
  }

  /** The name on disk: never that of a file that is finished already. */
  #name(name) {
    let free = name;
    for (let n = 1; this.#log.files.has(free); n += 1) free = `${name}~${n}`;
    return free;
  }

  async size(name) {
    return this.#size(this.#name(name));
  }

  exact(name) {
    return this.#name(name);
  }

  async published(name) {
    const file = this.#log.files.get(name);
    if (!file || file.folder) return undefined;
    const handle = await lock(await this.#folder.getFileHandle(name));
    return new Part({ handle, count: 0, shut: () => handle.close() });
  }

  async #size(exact) {
    const open = this.#open.get(exact);
    if (open) return (await open).handle.getSize();
    try {
      return (await this.file(exact)).size;
    } catch (error) {
      if (error.name === "NotFoundError") return undefined;
      throw error;
    }
  }

  async open(name, make) {
    const exact = this.#name(name);
    let opening = this.#open.get(exact);
    if (!opening) {
      // Chromium on Linux and macOS refuses the site's storage until it restarts once a file
      // is made in a folder that was deleted with the site's data, so look for the folder first.
      const folder = make
        ? navigator.storage.getDirectory().then((root) => root.getDirectoryHandle(this.#folder.name))
        : Promise.resolve(this.#folder);
      opening = folder
        .then((at) => at.getFileHandle(exact, { create: make }))
        .then(lock)
        .then((handle) => {
          const shut = () => {
            handle.close();
            if (this.#open.get(exact) === opening) this.#open.delete(exact);
          };
          return { handle, count: 0, shut };
        });
      this.#open.set(exact, opening);
    }
    try {
      return new Part(await opening);
    } catch (error) {
      if (this.#open.get(exact) === opening) this.#open.delete(exact);
      if (error.name === "NotFoundError" && !make) return undefined;
      return this.#failed(error);
    }
  }

  async #shut(exact) {
    const open = await this.#open.get(exact)?.catch(() => undefined);
    open?.shut();
  }

  /** A file is whole. From here on it is never changed, and the person sees it. */
  async keep(name, about) {
    const exact = this.#name(name);
    const file = JSON.parse(about);
    try {
      if (!file.folder) {
        await this.#shut(exact);
        const size = await this.#size(exact);
        if (size === undefined || size !== (file.size ?? size)) throw new Error("the file is gone");
        file.size = size;
      }
      file.path = this.#freePath(file.path);
      file.at = Date.now();
      this.#log.change({ file: exact, to: file });
      this.#kept();
    } catch (error) {
      this.#failed(error);
    }
    await this.clear(`${name}.tree`).catch(() => {}); // It goes with the old parts.
  }

  /** Two files are never shown under one name, also where a folder of
   * downloads does not tell `A` from `a`. */
  #freePath(path) {
    return freePath(path, this.#log.files.values());
  }

  /** Removes the unfinished files whose name starts so. */
  async clear(prefix) {
    for (const name of await this.#names()) {
      if (!name.startsWith(prefix) || this.#log.files.has(name)) continue;
      await this.#shut(name);
      await this.#folder.removeEntry(name).catch((error) => {
        if (error.name !== "NotFoundError") this.#failed(error);
      });
    }
  }

  // --- For the page ---

  files() {
    return [...this.#log.files].map(([name, file]) => ({ name, ...file }));
  }

  /** A `File` that stays on disk until somebody reads it. */
  async file(name) {
    return (await this.#folder.getFileHandle(name)).getFile();
  }

  async drop(name) {
    if (!this.#log.files.get(name)?.folder) await this.#folder.removeEntry(name);
    this.#change({ file: name });
  }

  /** What is here of files that are not whole. */
  async unfinished() {
    const names = (await this.#names()).filter((name) => !this.#log.files.has(name));
    const sizes = await Promise.all(names.map((name) => this.#size(name)));
    return { files: names.length, bytes: sizes.reduce((sum, size) => sum + (size ?? 0), 0) };
  }
}
