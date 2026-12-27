// Generates rank_vectors.json from fractional-indexing 4.0.0 (npm, CC0-1.0), default alphabet only.
// Usage: node rank_vectors.gen.mjs <path to fractional-indexing/src/index.js> > rank_vectors.json
// The tarball used (2026-10-24): https://registry.npmjs.org/fractional-indexing/-/fractional-indexing-4.0.0.tgz,
// integrity sha512-Nr2P1Yyaj2sy1Qdt/wI3GcByxrUdbSKg5+cGvw8f18hT2SkQt6V72iOjBpk7IO3UkzBsdlGRs2a4z6dLrJprgw==.
const mod = await import(process.argv[2]);
const { generateKeyBetween, generateNKeysBetween } = mod;
let seed = 0x2026_1024;
function rnd() { seed ^= seed << 13; seed >>>= 0; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed / 4294967296; }
const between = [];
const n_between = [];
const errors = [];
function rec(a, b) {
  try { const r = generateKeyBetween(a, b); between.push([a, b, r]); return r; }
  catch (e) { errors.push({ fn: 'between', a, b, error: String(e.message) }); return null; }
}
// Random list building.
let list = [];
for (let i = 0; i < 1500; i++) {
  const pos = Math.floor(rnd() * (list.length + 1));
  const a = pos === 0 ? null : list[pos - 1];
  const b = pos === list.length ? null : list[pos];
  const r = rec(a, b);
  list.splice(pos, 0, r);
}
// Repeated insertion at one spot (front, back, middle) to grow long keys.
let lo = 'a0', hi = 'a1';
for (let i = 0; i < 80; i++) { const m = rec(lo, hi); if (i % 2) lo = m; else hi = m; }
let x = null; for (let i = 0; i < 200; i++) x = rec(null, x ?? 'a0');
let y = null; for (let i = 0; i < 200; i++) y = rec(y ?? 'a0', null);
// Swapped order (4.0.0 swaps a > b).
for (let i = 0; i < 50; i++) { const p = Math.floor(rnd() * (list.length - 1)); rec(list[p + 1], list[p]); }
// N keys.
for (const [a, b] of [[null, null], ['a0', null], [null, 'a0'], ['a0', 'a1'], ['a0', 'a0V'], ['Zz', 'a0']]) {
  for (const n of [0, 1, 2, 3, 5, 10, 33]) {
    try { n_between.push([a, b, n, generateNKeysBetween(a, b, n)]); }
    catch (e) { errors.push({ fn: 'n_between', a, b, n, error: String(e.message) }); }
  }
}
// Invalid inputs.
for (const [a, b] of [['a0', 'a0'], ['a00', null], ['', null], [null, 'A00000000000000000000000000'], ['a', null], ['b1', null]]) rec(a, b);
process.stdout.write(JSON.stringify({ source: 'fractional-indexing 4.0.0 (npm, CC0-1.0), default alphabet', between, n_between, errors }, null, 0));
