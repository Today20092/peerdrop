// Time just name selection in the browser store. Pass the file URL of an
// older opfs.mjs to run the same workload against the previous implementation.
const { Paths, freePath } = await import(process.argv[2] ?? "./peer/opfs.js");
const paths = Array.from({ length: 3000 }, (_, i) => `photos/${i % 30}/São Paulo-${i}.jpg`);

function run(input) {
  const start = performance.now();
  const index = Paths && new Paths();
  const files = [];
  for (const path of input) {
    const chosen = index ? index.free(path) : freePath(path, files);
    if (chosen !== path) throw new Error("a distinct path was renamed");
    const file = { path: chosen };
    files.push(file);
    index?.add(file);
  }
  return performance.now() - start;
}

run(paths.slice(0, 100));
const samples = Array.from({ length: 5 }, () => run(paths));
console.log(JSON.stringify({ items: paths.length, samples_ms: samples, median_ms: samples.toSorted((a, b) => a - b)[2] }));
