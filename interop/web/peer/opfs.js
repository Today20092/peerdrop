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

/** Compare a new name only with its ancestors and possible suffixes. A folder
 * stays taken while any of its children remains, even after it is dropped. */
export class Paths {
  #leaves = new Set();
  #taken = new Map();
  #suffix = new Map();

  add(file) {
    this.#count(file, 1);
  }

  remove(file) {
    this.#count(file, -1);
    this.#suffix.clear();
  }

  #count({ path, folder }, delta) {
    let key = fold(path);
    if (!folder) {
      if (delta > 0) this.#leaves.add(key);
      else this.#leaves.delete(key);
    }
    while (key) {
      const count = (this.#taken.get(key) ?? 0) + delta;
      if (count) this.#taken.set(key, count);
      else this.#taken.delete(key);
      key = key.slice(0, Math.max(0, key.lastIndexOf("/")));
    }
  }

  free(path) {
    const parts = path.split("/");
    let prefix = "";
    for (const [i, part] of parts.entries()) {
      const last = i === parts.length - 1;
      const busy = last ? this.#taken : this.#leaves;
      let name = part;
      const key = fold(prefix + part);
      if (busy.has(key)) {
        const dot = last ? part.lastIndexOf(".") : -1;
        const stem = dot > 0 ? part.slice(0, dot) : part;
        const suffix = part.slice(stem.length);
        // Recheck the last candidate. The save may have failed, or a folder
        // of this name may still be a suitable parent for another file.
        let n = (last && this.#suffix.get(key)) || 2;
        while (busy.has(fold(prefix + `${stem} (${n})${suffix}`))) n += 1;
        name = `${stem} (${n})${suffix}`;
        if (last) this.#suffix.set(key, n);
      }
      prefix += name + (last ? "" : "/");
    }
    return prefix;
  }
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
      // WebKit reports an already open state log as InvalidStateError.
      const busyLog = error.name === "InvalidStateError" && LOGS.includes(file.name);
      if (error.name !== "NoModificationAllowedError" && !busyLog) throw error;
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
    await folder.removeEntry(name);
  }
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
    for (const [file, to] of this.files) lines.push({ file, to });
    lines.push({ whole: this.#age + 1 });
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
    return (this.#open.size ??= this.#open.handle.getSize());
  }

  read(at, length) {
    const bytes = new Uint8Array(Math.min(length, Math.max(0, this.size() - at)));
    return bytes.subarray(0, this.#open.handle.read(bytes, { at }));
  }

  write(at, bytes) {
    try {
      writeAll(this.#open.handle, bytes, at);
    } catch (error) {
      this.#open.size = undefined;
      throw error;
    }
    if (this.#open.size !== undefined) {
      const end = at + bytes.length;
      if (end > this.#open.size) this.#open.size = end;
    }
  }

  truncate(length) {
    try {
      this.#open.handle.truncate(length);
    } catch (error) {
      this.#open.size = undefined;
      throw error;
    }
    this.#open.size = length;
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
  #parts = new Set();
  #paths = new Paths();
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
      store.#log = new Log(logs);
      // What is there from before proves that the browser keeps files. Only the page that shows
      // them lets the person download them, or make room in full storage.
      await probe(store.#folder).catch((error) => {
        if (!store.#log.values.size) throw error;
      });
      store.#lost = lost;
      store.#kept = kept;
      await store.#tidy();
      return store;
    } catch (error) {
      for (const log of logs) log.close();
      throw error;
    }
  }

  async #tidy() {
    // The log locks give this worker exclusive access until the page closes.
    const names = new Set();
    for await (const name of this.#folder.keys()) if (!LOGS.includes(name)) names.add(name);
    for (const name of names) {
      if (this.#log.files.has(name)) continue;
      try {
        const { lastModified } = await this.file(name);
        if (Date.now() - lastModified > PART_AGE_MS) {
          await this.#folder.removeEntry(name);
          continue;
        }
      } catch {} // One unfinished file that cannot be read must not hide the whole ones.
      this.#parts.add(name);
    }
    for (const [name, about] of this.#log.files) {
      if (!about.folder && !names.has(name)) this.#log.change({ file: name });
      else this.#paths.add(about);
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
    return new Part({ handle, count: 0, size: undefined, shut: () => handle.close() });
  }

  async #size(exact) {
    const open = this.#open.get(exact);
    if (open) {
      const state = await open;
      return (state.size ??= state.handle.getSize());
    }
    if (!this.#parts.has(exact)) return undefined;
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
      if (!make && !this.#parts.has(exact)) return undefined;
      // Chromium on Linux and macOS refuses the site's storage until it restarts once a file
      // is made in a folder that was deleted with the site's data, so look for the folder first.
      const folder = make
        ? navigator.storage.getDirectory().then((root) => root.getDirectoryHandle(this.#folder.name))
        : Promise.resolve(this.#folder);
      opening = folder
        .then((at) => at.getFileHandle(exact, { create: make }))
        .then((file) => {
          this.#parts.add(exact);
          return lock(file);
        })
        .then((handle) => {
          const shut = () => {
            handle.close();
            if (this.#open.get(exact) === opening) this.#open.delete(exact);
          };
          return { handle, count: 0, size: undefined, shut };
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
      file.path = this.#paths.free(file.path);
      file.at = Date.now();
      this.#log.change({ file: exact, to: file });
      this.#parts.delete(exact);
      this.#paths.add(file);
      this.#kept();
    } catch (error) {
      this.#failed(error);
    }
    await this.clear(`${name}.tree`).catch(() => {}); // It goes with the old parts.
  }

  /** Removes the unfinished files whose name starts so. */
  async clear(prefix) {
    // A tree has exactly one name. It is never published or suffixed.
    const candidates = prefix.endsWith(".tree") ? [prefix] : [...this.#parts];
    for (const name of candidates) {
      if (!name.startsWith(prefix) || !this.#parts.has(name)) continue;
      await this.#shut(name);
      if (this.#log.files.has(name)) continue;
      await this.#folder.removeEntry(name).catch((error) => {
        if (error.name !== "NotFoundError") this.#failed(error);
      });
      this.#parts.delete(name);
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
    const file = this.#log.files.get(name);
    if (!file) return;
    if (!file.folder) await this.#folder.removeEntry(name);
    this.#change({ file: name });
    this.#paths.remove(file);
  }

  /** What is here of files that are not whole. */
  async unfinished() {
    const names = [...this.#parts];
    const sizes = await Promise.all(names.map((name) => this.#size(name)));
    return { files: names.length, bytes: sizes.reduce((sum, size) => sum + (size ?? 0), 0) };
  }
}
