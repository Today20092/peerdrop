// BLAKE3 without keys, for the digest of a file (peerdrop-v2.md §7.2). Checked against another implementation in
// interop/python/tests/test_rtc.py. Written here so that the page needs no build and no download.

const IV = Int32Array.of(
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
);
const START = 1, END = 2, PARENT = 4, ROOT = 8;
const BLOCK = 64, CHUNK = 1024;

// Which word of the block each half round takes, for all seven rounds.
const ORDER = (() => {
  const next = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
  let row = next.map((_, i) => i);
  const all = [];
  for (let round = 0; round < 7; round++) {
    all.push(...row);
    row = next.map((i) => row[i]);
  }
  return Uint8Array.from(all);
})();
const COLUMNS = [[0, 4, 8, 12], [1, 5, 9, 13], [2, 6, 10, 14], [3, 7, 11, 15]];
const DIAGONALS = [[0, 5, 10, 15], [1, 6, 11, 12], [2, 7, 8, 13], [3, 4, 9, 14]];
const LANES = Uint8Array.from([...COLUMNS, ...DIAGONALS].flat());

const v = new Int32Array(16);

/** One block. Writes the new chaining value into `out`. */
function compress(cv, block, counter, length, flags, out) {
  v.set(cv);
  v.set(IV.subarray(0, 4), 8);
  v[12] = counter;
  v[13] = Math.floor(counter / 2 ** 32);
  v[14] = length;
  v[15] = flags;
  for (let round = 0, word = 0; round < 7; round++) {
    for (let lane = 0; lane < 32; lane += 4) {
      const a = LANES[lane], b = LANES[lane + 1], c = LANES[lane + 2], d = LANES[lane + 3];
      let va = v[a], vb = v[b], vc = v[c], vd = v[d], x;
      va = (va + vb + block[ORDER[word++]]) | 0;
      x = vd ^ va;
      vd = (x >>> 16) | (x << 16);
      vc = (vc + vd) | 0;
      x = vb ^ vc;
      vb = (x >>> 12) | (x << 20);
      va = (va + vb + block[ORDER[word++]]) | 0;
      x = vd ^ va;
      vd = (x >>> 8) | (x << 24);
      vc = (vc + vd) | 0;
      x = vb ^ vc;
      v[a] = va;
      v[b] = (x >>> 7) | (x << 25);
      v[c] = vc;
      v[d] = vd;
    }
  }
  for (let i = 0; i < 8; i++) out[i] = v[i] ^ v[i + 8];
}

export class Blake3 {
  #cv = IV.slice(); // of the chunk that is not full yet
  #block = new Uint8Array(BLOCK);
  #filled = 0; // bytes in #block
  #blocks = 0; // of this chunk, already compressed
  #chunks = 0;
  #tree = []; // the chaining values that wait for a right neighbour

  /** The block that is held back, because it may be the last one. */
  #words(size) {
    this.#block.fill(0, size);
    return littleEndian(this.#block);
  }

  update(data) {
    for (let at = 0; at < data.length; ) {
      if (this.#filled === BLOCK) this.#flush();
      const part = data.subarray(at, at + BLOCK - this.#filled);
      this.#block.set(part, this.#filled);
      this.#filled += part.length;
      at += part.length;
    }
    return this;
  }

  #flush() {
    const last = this.#blocks === CHUNK / BLOCK - 1;
    const flags = (this.#blocks === 0 ? START : 0) | (last ? END : 0);
    compress(this.#cv, this.#words(BLOCK), this.#chunks, BLOCK, flags, this.#cv);
    this.#filled = 0;
    this.#blocks++;
    if (!last) return;
    let cv = this.#cv;
    this.#cv = IV.slice();
    this.#blocks = 0;
    // As many pairs are complete as the new count of chunks has zeros at its end.
    for (let count = ++this.#chunks; count % 2 === 0; count /= 2) cv = parent(this.#tree.pop(), cv, 0);
    this.#tree.push(cv);
  }

  /** The 32 bytes. Nothing may be added afterwards. */
  digest() {
    const alone = this.#tree.length === 0;
    const flags = (this.#blocks === 0 ? START : 0) | END | (alone ? ROOT : 0);
    let cv = new Int32Array(8);
    compress(this.#cv, this.#words(this.#filled), this.#chunks, this.#filled, flags, cv);
    while (this.#tree.length) cv = parent(this.#tree.pop(), cv, this.#tree.length ? 0 : ROOT);
    const out = new DataView(new ArrayBuffer(32));
    cv.forEach((word, i) => out.setInt32(4 * i, word, true));
    return new Uint8Array(out.buffer);
  }
}

function parent(left, right, root) {
  const block = new Int32Array(16);
  block.set(left);
  block.set(right, 8);
  const out = new Int32Array(8);
  compress(IV, block, 0, BLOCK, PARENT | root, out);
  return out;
}

/** Every browser runs on a little-endian machine, so the words are already in order. */
function littleEndian(bytes) {
  return new Int32Array(bytes.buffer);
}
