// Plays the dishonest keeper of the log, for the demo and its tests: with the log's real private
// key, one line is taken out of the history, everything after it is renumbered and re-chained,
// and the export is made again. Every check the log's own key can answer then passes.
// Usage: node scripts/rebuild-log.mjs LOG_BUNDLE EXPORT_BUNDLE LOG_KEY_FILE OUT_BUNDLE
import { createPrivateKey, sign } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { decodeEntry, hex, leafHash, root, toB64 } from "../demo/verify.js";

const [logPath, exportPath, keyPath, out] = process.argv.slice(2);
const read = (path) => JSON.parse(readFileSync(path, "utf8"));
const log = read(logPath);
const exported = read(exportPath);
const bytes = (s) => new TextEncoder().encode(s);

// The line that goes: the first time someone looked at the areas to hide.
// Only the lines the export knew of: what was logged after it is not part of the story.
const entries = log.entries.slice(0, Number(exported.checkpoint.split("\n")[1])).map((line) => decodeEntry(line.data));
const gone = entries.findIndex((e) => e.event.type === "viewed" && e.event.what === "areas");
if (gone < 0) throw new Error("no line to take out");
entries.splice(gone, 1);

const heads = new Map();
const lines = [];
const leaves = [];
for (const [seq, entry] of entries.entries()) {
  const subject = entry.item ?? `case:${entry.case}`;
  const head = heads.get(subject) ?? { n: 0, prev: null };
  // Assigning to fields that already exist keeps their order, which the encoding depends on.
  Object.assign(entry, { seq, n: head.n, prev: head.prev });
  const data = JSON.stringify(entry);
  const leaf = await leafHash(bytes(data));
  heads.set(subject, { n: head.n + 1, prev: hex(leaf) });
  lines.push({ index: seq, data, subject });
  leaves.push(leaf);
}

const split = (n) => {
  let k = 1;
  while (k * 2 < n) k *= 2;
  return k;
};
// RFC 6962 audit path of leaf m, from the bottom up.
async function path(m, from, to) {
  if (to - from === 1) return [];
  const k = split(to - from);
  return m < from + k
    ? [...(await path(m, from, from + k)), await root(leaves.slice(from + k, to))]
    : [...(await path(m, from + k, to)), await root(leaves.slice(from, from + k))];
}

const wanted = new Set(exported.entries.map((line) => {
  const e = decodeEntry(line.data);
  return e.item ?? `case:${e.case}`;
}));
const size = leaves.length;
const shown = [];
for (const { index, data, subject } of lines) {
  if (wanted.has(subject)) shown.push({ index, data, proof: (await path(index, 0, size)).map(toB64) });
}

const name = exported.checkpoint.split("\n")[0];
const text = `${name}\n${size}\n${toB64(await root(leaves))}\n`;
const seed = Buffer.from(readFileSync(keyPath, "utf8").trim(), "hex");
const privateKey = createPrivateKey({ key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8" });
// The key id, the first four bytes of the signature, stays what it was.
const before = exported.checkpoint.split("\n").find((l) => l.startsWith(`— ${name} `));
const keyId = Buffer.from(before.split(" ")[2], "base64").subarray(0, 4);
const signature = Buffer.concat([keyId, sign(null, bytes(text), privateKey)]).toString("base64");

writeFileSync(out, JSON.stringify({ ...exported, checkpoint: `${text}\n— ${name} ${signature}\n`, entries: shown, consistency: [] }));
console.log(`took out line ${gone}; ${size} lines re-signed`);
