// Many streams over one ordered channel, as in docs/protocol/extensions/lan-bindings.md, section 3.

const [DATA, FIN, RESET, STOP, CREDIT, STREAMS, CLOSE, PING] = [0, 1, 2, 3, 4, 5, 6, 7];
const HEAD = 7;
const MOST = 16384; // bytes in one frame
const WINDOW = 1 << 20, WHOLE = 1 << 24; // room at first: of a stream, of all together
const OPEN = 32; // streams of a kind at first
const ALL = 0xffffffff;
const HELD = 1 << 18; // bytes of a stream that wait here before `write` does
const WORDS = 1024; // short frames that wait to leave
const QUIET = 10_000, SILENT = 30_000, LAST = 5000; // milliseconds
export const LARGEST = HEAD + MOST;
export const DONE = 0, PROTOCOL_ERROR = 1;

/** A stream or the connection is over. */
export class Gone extends Error {}
/** The other peer broke a rule: the connection ends with code 1. */
export class Broken extends Error {}

/** Something that changes, for those who wait until it did. */
class Change {
  #next = Promise.withResolvers();
  wait() {
    return this.#next.promise;
  }
  tell() {
    this.#next.resolve();
    this.#next = Promise.withResolvers();
  }
}

export function frame(kind, stream, body = new Uint8Array()) {
  const whole = new Uint8Array(HEAD + body.length);
  const head = new DataView(whole.buffer);
  head.setUint8(0, kind);
  head.setUint32(1, stream);
  head.setUint16(5, body.length);
  whole.set(body, HEAD);
  return whole;
}

function number(kind, stream, value) {
  const whole = frame(kind, stream, new Uint8Array(4));
  new DataView(whole.buffer).setUint32(HEAD, value);
  return whole;
}

export function join(parts) {
  const whole = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let at = 0;
  for (const part of parts) {
    whole.set(part, at);
    at += part.length;
  }
  return whole;
}

/** Both directions of a stream. The missing one of a one-way stream is over from the start. */
class Stream {
  changed = new Change();
  out = []; // parts that wait to leave
  waiting = 0;
  maySend = WINDOW;
  ending = false;
  left = false; // whether FIN did
  got = []; // parts that nobody read yet
  mayTake = WINDOW;
  eaten = 0;
  resetWith = null;
  stopping = false;
  accepted = true; // false while a stream of the other side waits for this one to take it

  constructor(mux, id, sends, receives) {
    this.mux = mux;
    this.id = id;
    this.sent = !sends; // whether FIN or RESET left
    this.received = !receives;
    this.settled = !receives; // whether this side is through with what it receives
  }

  async write(data) {
    for (let at = 0; at < data.length; at += MOST) {
      this.#writable();
      const part = data.slice(at, at + MOST);
      this.out.push(part);
      this.waiting += part.length;
      this.mux.pump();
      while (this.waiting > HELD) {
        await this.changed.wait();
        this.#writable();
      }
    }
  }

  #writable() {
    this.mux.alive();
    if (this.sent || this.ending) throw new Gone("this side of the stream is over");
  }

  /** Ends this side. Resolves once all of it left. */
  async finish() {
    this.#writable();
    this.ending = true;
    this.mux.pump();
    while (!this.sent) {
      this.mux.alive();
      await this.changed.wait();
    }
    if (!this.left) throw new Gone("this side of the stream was cut off");
  }

  reset(code) {
    if (!this.sent) this.cut(code);
  }

  cut(code) {
    this.out = [];
    this.waiting = 0;
    this.sent = true;
    if (this.received && !this.got.length) this.settled = true; // there is nothing left to read
    this.mux.say(number(RESET, this.id, code));
    this.changed.tell();
    this.mux.forget(this);
  }

  settle() {
    this.settled = true;
    this.changed.tell();
    this.mux.forget(this);
  }

  /** The next bytes, or null at the end. */
  async read() {
    while (!this.got.length) {
      if (this.resetWith !== null || this.stopping) throw new Gone("the stream was cut off");
      if (this.received) {
        this.settle();
        return null;
      }
      this.mux.alive();
      await this.changed.wait();
    }
    const part = this.got.shift();
    this.mux.ate(part.length);
    this.eaten += part.length;
    if (this.eaten >= WINDOW / 2 && !this.received) {
      this.mux.say(number(CREDIT, this.id, this.eaten));
      this.mayTake += this.eaten;
      this.eaten = 0;
    }
    return part;
  }

  /** The reader wants no more. */
  stop(code) {
    if (this.stopping) return;
    this.stopping = true;
    this.drop();
    if (this.received) return this.settle();
    this.mux.say(number(STOP, this.id, code));
    this.changed.tell();
  }

  drop() {
    for (const part of this.got) this.mux.ate(part.length);
    this.got = [];
  }

  /** What the other peer said about this stream. */
  take(kind, body) {
    if (kind === DATA || kind === FIN || kind === RESET) {
      if (this.received) throw new Broken("more on a stream that ended");
      if (kind === DATA) {
        this.mayTake -= body.length;
        if (this.mayTake < 0) throw new Broken("more on a stream than it had room for");
        if (this.stopping) this.mux.ate(body.length);
        else this.got.push(body);
        return this.changed.tell();
      }
      this.received = true;
      if (kind === RESET) {
        this.resetWith = body;
        this.drop();
      }
      return kind === RESET || this.stopping ? this.settle() : this.changed.tell();
    }
    if (this.sent) return; // it crossed the end of the stream
    if (kind === CREDIT) {
      this.maySend += body;
      this.mux.pump();
    } else {
      this.cut(body);
    }
  }
}

/** A connection. `channel` has `write(bytes)`, which returns a promise, `close()` and `abort()`. */
export class Mux {
  #channel;
  #ours;
  #streams = new Map(); // those that are not over
  #opened = { 0: 0, 2: 0 }; // how many of each kind this side opened, and how many it may
  #mayOpen = { 0: OPEN, 2: OPEN };
  #theirs = { 0: 0, 2: 0 }; // how many the other side opened, how many of them are over, and what it was told
  #over = { 0: 0, 2: 0 };
  #told = { 0: OPEN, 2: OPEN };
  #new = { 0: [], 2: [] };
  #maySend = WHOLE;
  #mayTake = WHOLE;
  #eaten = 0;
  #turns = [];
  #words = [];
  #held = new Uint8Array();
  #changed = new Change();
  #ended = Promise.withResolvers();
  #reason = null;
  #closing = null;
  #pumping = false;
  #said = performance.now();
  #heard = performance.now();
  #clock;

  constructor(channel, initiator) {
    this.#channel = channel;
    this.#ours = initiator ? 0 : 1;
    this.#clock = setInterval(() => {
      const now = performance.now();
      if (now - this.#heard >= SILENT) this.lost("connection lost: timed out");
      else if (now - this.#said >= QUIET) this.say(frame(PING, 0));
    }, 1000);
  }

  get reason() {
    return this.#reason;
  }
  get closed() {
    return this.#ended.promise;
  }
  /** For the vectors. */
  get streams() {
    return this.#streams;
  }

  alive() {
    if (this.#reason) throw new Gone(this.#reason);
  }

  openBi() {
    return this.#open(0);
  }
  openUni() {
    return this.#open(2);
  }
  acceptBi() {
    return this.#accept(0);
  }
  acceptUni() {
    return this.#accept(2);
  }

  async #open(way) {
    while (this.#opened[way] >= this.#mayOpen[way]) {
      this.alive();
      await this.#changed.wait();
    }
    this.alive();
    const id = this.#opened[way]++ * 4 + way + this.#ours;
    const stream = new Stream(this, id, true, way === 0);
    this.#streams.set(id, stream);
    this.#turns.push(stream);
    return stream;
  }

  async #accept(way) {
    while (!this.#new[way].length) {
      this.alive();
      await this.#changed.wait();
    }
    const stream = this.#new[way].shift();
    stream.accepted = true;
    if (!this.#streams.has(stream.id)) this.#free(way);
    return stream;
  }

  close(code) {
    if (this.#reason) return;
    this.#closing = code;
    this.#end(`closed by this peer: ${code}`);
  }

  /** The channel is gone. */
  lost(reason = "connection lost") {
    this.#end(reason);
  }

  #end(reason) {
    if (this.#reason) return;
    this.#reason = reason;
    clearInterval(this.#clock);
    for (const stream of this.#streams.values()) stream.changed.tell();
    this.#changed.tell();
    this.#ended.resolve(reason);
    this.pump();
    setTimeout(() => this.#channel.abort(), LAST);
  }

  say(word) {
    this.#words.push(word);
    this.pump();
  }

  ate(count) {
    this.#eaten += count;
    if (this.#eaten >= WHOLE / 2) {
      this.say(number(CREDIT, ALL, this.#eaten));
      this.#mayTake += this.#eaten;
      this.#eaten = 0;
    }
  }

  /** Once both directions are over. Then there is a place for another one. */
  forget(stream) {
    if (!stream.sent || !stream.settled || !this.#streams.delete(stream.id)) return;
    // One that nobody took yet still waits in memory, so it keeps its place.
    if ((stream.id & 1) !== this.#ours && stream.accepted) this.#free(stream.id & 2);
  }

  #free(way) {
    const most = ++this.#over[way] + OPEN;
    if (most - this.#told[way] >= OPEN / 2) {
      this.#told[way] = most;
      this.say(number(STREAMS, way, most));
    }
  }

  /** The next bytes of the channel. */
  read(data) {
    if (this.#reason) return;
    this.#heard = performance.now();
    this.#held = this.#held.length ? join([this.#held, data]) : data;
    try {
      while (!this.#reason && this.#held.length >= HEAD) {
        const head = new DataView(this.#held.buffer, this.#held.byteOffset);
        const [kind, id, length] = [head.getUint8(0), head.getUint32(1), head.getUint16(5)];
        const empty = kind === FIN || kind === PING;
        const fits = kind === DATA ? length >= 1 && length <= MOST : length === (empty ? 0 : 4);
        if (kind > PING || !fits || ((kind === CLOSE || kind === PING) && id)) {
          throw new Broken(`a bad frame of kind ${kind}`);
        }
        if (this.#held.length < HEAD + length) break;
        const body = kind === DATA || empty ? this.#held.slice(HEAD, HEAD + length) : head.getUint32(HEAD);
        this.#held = this.#held.subarray(HEAD + length);
        this.#take(kind, id, body);
        if (this.#words.length > WORDS) throw new Broken("it asks and does not read");
      }
    } catch (error) {
      if (!(error instanceof Broken)) throw error;
      this.close(PROTOCOL_ERROR);
    }
  }

  #take(kind, id, body) {
    if (kind === PING) return;
    if (kind === CLOSE) return this.#end(`closed by peer: ${body}`);
    if (kind === CREDIT && id === ALL) {
      this.#maySend += body;
      return this.pump();
    }
    if (kind === STREAMS) {
      if (id !== 0 && id !== 2) throw new Broken("no such kind of stream");
      this.#mayOpen[id] = Math.max(this.#mayOpen[id], body);
      return this.#changed.tell();
    }
    const sending = kind === DATA || kind === FIN || kind === RESET;
    if (kind === DATA) {
      this.#mayTake -= body.length;
      if (this.#mayTake < 0) throw new Broken("more than there was room for");
    }
    const way = id & 2;
    const own = (id & 1) === this.#ours;
    if (way && own === sending) throw new Broken("the wrong way on a one-way stream");
    if (own && id >>> 2 >= this.#opened[way]) throw new Broken("a stream that nobody opened");
    if (!own) this.#admit(id);
    const stream = this.#streams.get(id);
    if (stream) stream.take(kind, body);
    else if (sending) throw new Broken("more on a stream that ended");
  }

  /** Opens a stream of the other side, and those before it. */
  #admit(id) {
    const way = id & 2;
    const index = id >>> 2;
    if (index >= this.#told[way]) throw new Broken("more streams than there was room for");
    while (this.#theirs[way] <= index) {
      const stream = new Stream(this, this.#theirs[way]++ * 4 + (id & 3), !way, true);
      stream.accepted = false;
      this.#streams.set(stream.id, stream);
      if (!way) this.#turns.push(stream);
      this.#new[way].push(stream);
    }
    this.#changed.tell();
  }

  /** First the short words, then one frame of each stream in turn. */
  #next() {
    if (this.#words.length) return this.#words.shift();
    for (let left = this.#turns.length; left > 0; left--) {
      const stream = this.#turns.shift();
      if (stream.sent) continue;
      this.#turns.push(stream);
      const room = Math.min(stream.maySend, this.#maySend);
      if (stream.out.length && room > 0) {
        let part = stream.out.shift();
        if (part.length > room) {
          stream.out.unshift(part.subarray(room));
          part = part.subarray(0, room);
        }
        stream.waiting -= part.length;
        stream.maySend -= part.length;
        this.#maySend -= part.length;
        stream.changed.tell();
        return frame(DATA, stream.id, part);
      }
      if (stream.ending && !stream.out.length) {
        stream.sent = stream.left = true;
        stream.changed.tell();
        this.forget(stream);
        return frame(FIN, stream.id);
      }
    }
    return null;
  }

  /** Writes what may leave, one frame after the other. Only one of these runs at a time. */
  async pump() {
    if (this.#pumping) return;
    this.#pumping = true;
    try {
      let next;
      while (!this.#reason && (next = this.#next())) {
        this.#said = performance.now();
        await this.#channel.write(next);
      }
      this.#pumping = false;
      if (!this.#reason) return;
      this.#pumping = true; // for good
      if (this.#closing !== null) await this.#channel.write(number(CLOSE, 0, this.#closing));
    } catch {
      this.lost();
    }
    this.#channel.close();
  }
}
