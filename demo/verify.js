// A second implementation of `custody verify`, written from the same formats and using only
// WebCrypto. test.mjs checks that it and the Rust verifier fail the same checks.

const text = new TextEncoder();
const b64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
export const toB64 = (bytes) => btoa(String.fromCharCode(...bytes));
export const hex = (bytes) => [...bytes].map((b) => b.toString(16).padStart(2, "0")).join("");

async function sha256(...parts) {
  const all = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    all.set(p, at);
    at += p.length;
  }
  return new Uint8Array(await crypto.subtle.digest("SHA-256", all));
}

const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);

// ---- RFC 6962 / RFC 9162 ----

export const leafHash = (data) => sha256(Uint8Array.of(0), data);
export const nodeHash = (l, r) => sha256(Uint8Array.of(1), l, r);
const half = (n) => Math.floor(n / 2);

export async function root(leaves) {
  if (leaves.length === 0) return sha256();
  let level = leaves;
  // Pairing neighbours and carrying an odd one up gives the same tree as the recursive split.
  while (level.length > 1) {
    const next = [];
    for (let i = 0; i + 1 < level.length; i += 2) next.push(await nodeHash(level[i], level[i + 1]));
    if (level.length % 2) next.push(level[level.length - 1]);
    level = next;
  }
  return level[0];
}

export async function verifyInclusion(leaf, index, size, proof, expected) {
  if (index >= size) return false;
  let f = index, s = size - 1, r = leaf;
  for (const p of proof) {
    if (s === 0) return false;
    if (f % 2 === 1 || f === s) {
      r = await nodeHash(p, r);
      while (f % 2 === 0 && f !== 0) [f, s] = [half(f), half(s)];
    } else {
      r = await nodeHash(r, p);
    }
    [f, s] = [half(f), half(s)];
  }
  return s === 0 && same(r, expected);
}

export async function verifyConsistency(oldSize, newSize, proof, oldRoot, newRoot) {
  if (oldSize > newSize) return false;
  if (oldSize === newSize) return proof.length === 0 && same(oldRoot, newRoot);
  if (oldSize === 0) return proof.length === 0 && same(oldRoot, await sha256());
  const path = [...proof];
  const powerOfTwo = Number.isInteger(Math.log2(oldSize));
  const first = powerOfTwo ? oldRoot : path.shift();
  if (!first) return false;
  let f = oldSize - 1, s = newSize - 1;
  while (f % 2 === 1) [f, s] = [half(f), half(s)];
  let fr = first, sr = first;
  for (const c of path) {
    if (s === 0) return false;
    if (f % 2 === 1 || f === s) {
      fr = await nodeHash(c, fr);
      sr = await nodeHash(c, sr);
      while (f % 2 === 0 && f !== 0) [f, s] = [half(f), half(s)];
    } else {
      sr = await nodeHash(sr, c);
    }
    [f, s] = [half(f), half(s)];
  }
  return s === 0 && same(fr, oldRoot) && same(sr, newRoot);
}

// ---- C2SP signed note and checkpoint ----

// Signature types of a note: the log's own Ed25519, and a witness's timestamped cosignature/v1.
const LOG = 1, WITNESS = 4;

async function keyId(name, kind, publicKey) {
  return (await sha256(text.encode(name), Uint8Array.of(10, kind), publicKey)).slice(0, 4);
}

export async function parseKey(encoded, kind = LOG) {
  const [name, id, ...rest] = encoded.trim().split("+");
  const data = b64(rest.join("+"));
  if (!name || /\s/.test(name) || data.length !== 33 || data[0] !== kind) throw new Error("malformed verifier key");
  const raw = data.slice(1);
  if (id !== hex(await keyId(name, kind, raw))) throw new Error("malformed verifier key");
  return { name, raw, key: await crypto.subtle.importKey("raw", raw, "Ed25519", false, ["verify"]) };
}

/** The signed text, and the bytes after the key id on the first line that names this key. */
async function signatureOf(note, verifier, kind) {
  const split = note.lastIndexOf("\n\n");
  if (split < 0 || !note.endsWith("\n")) throw new Error("malformed signed note");
  const signed = note.slice(0, split + 1);
  const id = await keyId(verifier.name, kind, verifier.raw);
  for (const line of note.slice(split + 2).split("\n").slice(0, -1)) {
    const m = /^\u2014 (\S+) (\S+)$/.exec(line);
    if (!m) throw new Error("malformed signed note");
    const data = b64(m[2]);
    if (m[1] === verifier.name && same(data.slice(0, 4), id)) return { signed, data: data.slice(4) };
  }
  throw new Error("no signature from the expected key");
}

/** The time, in seconds since 1970, at which the witness says it cosigned the note. */
export async function openCosignature(note, witness) {
  const { signed, data } = await signatureOf(note, witness, WITNESS);
  if (data.length !== 72) throw new Error("signature does not verify");
  const time = new DataView(data.buffer, data.byteOffset).getBigUint64(0);
  const message = text.encode(`cosignature/v1\ntime ${time}\n${signed}`);
  if (!(await crypto.subtle.verify("Ed25519", witness.key, data.slice(8), message))) throw new Error("signature does not verify");
  return Number(time);
}

export async function openCheckpoint(note, verifier) {
  const { signed, data } = await signatureOf(note, verifier, LOG);
  if (!(await crypto.subtle.verify("Ed25519", verifier.key, data, text.encode(signed)))) throw new Error("signature does not verify");
  const [origin, size, rootText] = signed.split("\n");
  if (origin !== verifier.name || !/^(0|[1-9]\d*)$/.test(size)) throw new Error("malformed checkpoint");
  const tree = b64(rootText);
  if (tree.length !== 32) throw new Error("malformed checkpoint");
  return { origin, size: Number(size), root: tree };
}

// ---- Entries ----

const str = (v) => typeof v === "string";
const uint = (v) => Number.isSafeInteger(v) && v >= 0;
const optional = (v) => v === null || str(v);
const FILE = { name: str, media_type: str, size: uint, chunk_size: uint, root: str };
const EVENTS = {
  case_opened: { kind: str, title: str },
  access_granted: { user: str, role: str },
  access_revoked: { user: str },
  received: { file: FILE },
  derived: { file: FILE, source_item: str, source_root: str, regions_sha256: str },
  regions_saved: { sha256: str },
  preview_made: { preview_sha256: str, thumbnail_sha256: str },
  viewed: { what: str },
  denied: { what: str },
  exported: { export_id: str, recipient: str },
  retention_set: { policy: str, until: optional },
  hold_set: { reason: str },
  hold_released: { reason: str },
  deleted: { reason: str, root: str },
};
// What a camera signed goes with a file that was received, and with nothing else.
const CAPTURE = { camera: str, head: str, seconds: uint, closed: (v) => typeof v === "boolean" };
const eventShape = (e) => ({ type: str, ...EVENTS[e.type], ...(e.type === "received" && "capture" in e ? { capture: CAPTURE } : {}) });
const ENTRY = {
  v: (v) => v === 1, seq: uint, time: str, actor: str, case: str, item: optional, n: uint, prev: optional,
  event: (e) => !!e && Object.hasOwn(EVENTS, e.type) && shaped(e, eventShape(e)),
};

// The same fields, in the same order, with nothing added: one reading of the signed bytes.
function shaped(value, shape) {
  if (!value || typeof value !== "object") return false;
  const keys = Object.keys(value);
  const names = Object.keys(shape);
  return keys.length === names.length && names.every((k, i) =>
    keys[i] === k && (typeof shape[k] === "function" ? shape[k](value[k]) : shaped(value[k], shape[k])));
}

export function decodeEntry(data) {
  try {
    const entry = JSON.parse(data);
    return shaped(entry, ENTRY) && JSON.stringify(entry) === data ? entry : null;
  } catch {
    return null;
  }
}

// ---- What a camera signs while it records ----

const CAMERA = "custody-camera/v1\n";
const LINK = { recording: str, seq: uint, time_ms: uint, size: uint, sha256: str, prev: optional, last: (v) => typeof v === "boolean" };

/** A link is a note signed by the camera, in one exact encoding. Null for anything else. */
export async function openLink(note, camera) {
  try {
    const { signed, data } = await signatureOf(note, camera, LOG);
    if (!(await crypto.subtle.verify("Ed25519", camera.key, data, text.encode(signed)))) return null;
    if (!signed.startsWith(CAMERA) || !signed.endsWith("\n")) return null;
    const line = signed.slice(CAMERA.length, -1);
    const link = JSON.parse(line);
    return shaped(link, LINK) && JSON.stringify(link) === line ? link : null;
  } catch {
    return null;
  }
}

/** Takes the next link into `chain`, or says why it is not the next one. */
async function pushLink(chain, note, camera) {
  const link = await openLink(note, camera);
  if (!link) return "is not signed by this camera";
  if (chain.closed) return "comes after the camera closed the recording";
  const n = chain.hashes.length;
  if (n > 0 && link.recording !== chain.recording) return "belongs to another recording";
  if (link.seq !== n) return "is out of order: a second is missing or was moved";
  if (link.prev !== (n > 0 ? chain.head : null)) return "does not follow the link before it";
  if (link.last !== (link.size === 0)) return "closes the recording with footage, or is empty without closing it";
  if (n === 0) chain.recording = link.recording;
  chain.hashes.push(link.sha256);
  chain.bytes += link.size;
  chain.closed = link.last;
  chain.head = hex(await sha256(text.encode(note)));
  return null;
}

/** The hash of each piece of the file that the links name; bytes beyond them go to the last. */
export async function pieceHashes(data, links) {
  const hashes = [];
  let at = 0;
  for (const [i, note] of links.entries()) {
    let size = 0;
    try {
      size = JSON.parse(note.split("\n")[1]).size || 0;
    } catch {
      // A link that cannot be read names nothing; the chain check says so.
    }
    const end = i === links.length - 1 ? data.length : Math.min(data.length, at + size);
    hashes.push(hex(await sha256(data.subarray(at, end))));
    at = end;
  }
  return hashes;
}

// ---- The bundle ----

export const validId = (id) => /^[A-Za-z0-9_-]{1,64}$/.test(id);
const proofOf = (list) => {
  try {
    const hashes = (list ?? []).map(b64);
    return hashes.every((h) => h.length === 32) ? hashes : null;
  } catch {
    return null;
  }
};

export async function contentRoot(data, chunkSize) {
  const leaves = [];
  for (let at = 0; at < data.length; at += chunkSize) leaves.push(await leafHash(data.subarray(at, at + chunkSize)));
  return root(leaves);
}

const fileRecord = (history) => history?.find(({ e }) => e.event.file)?.e.event.file;

/** `files` is a Map from item id to the bytes found under content/. */
export async function verify(bundle, files, { pinnedKey, seen, witnesses = [], quorum, cameras = [] } = {}) {
  const findings = [];
  const add = (status, check, detail) => findings.push({ status, check, detail });
  const check = (ok, name, pass, fail) => add(ok ? "pass" : "fail", name, ok ? pass : fail);
  const done = () => ({ findings, ok: findings.every((f) => f.status !== "fail") });

  if (bundle.format !== "custody-bundle/1") {
    add("fail", "format", `unknown format ${bundle.format}`);
    return done();
  }
  let key, now;
  try {
    key = await parseKey(pinnedKey ?? bundle.log_key);
    if (!pinnedKey) add("note", "key.pinned", "key taken from the bundle: this shows that the bundle agrees with itself, not who signed it");
    now = await openCheckpoint(bundle.checkpoint, key);
  } catch (e) {
    add("fail", "checkpoint.signature", e.message);
    return done();
  }
  add("pass", "checkpoint.signature", `signed by ${key.name}, ${now.size} entries`);
  // With a quorum, one witness that did not sign is worth knowing but not a failure by itself.
  const missing = quorum === undefined ? "fail" : "note";
  const distinct = [...new Set(witnesses.map((k) => k.trim()))];
  let signed = 0;
  for (const encoded of distinct) {
    let witness;
    try {
      witness = await parseKey(encoded, WITNESS);
    } catch (e) {
      add("fail", "checkpoint.witnessed", `the witness key: ${e.message}`);
      continue;
    }
    try {
      const time = await openCosignature(bundle.checkpoint, witness);
      signed += 1;
      add("pass", "checkpoint.witnessed", `cosigned by ${witness.name} at Unix time ${time}`);
    } catch {
      add(missing, "checkpoint.witnessed", `no valid cosignature from ${witness.name}: the witness has not seen this log`);
    }
  }
  if (quorum !== undefined) {
    add(quorum > 0 && signed >= quorum ? "pass" : "fail", "checkpoint.witnessed", `${signed} of ${distinct.length} witnesses cosigned and ${quorum} are required`);
  }
  const isLog = bundle.scope.kind === "log";

  const histories = new Map();
  const leaves = [];
  let previous = -1, bad = 0;
  for (const line of bundle.entries) {
    leaves.push(await leafHash(text.encode(line.data)));
    const leaf = leaves[leaves.length - 1];
    if (line.index <= previous) {
      add("fail", "entry.order", `entry ${line.index} is repeated or out of order`);
      bad++;
      continue;
    }
    previous = line.index;
    if (!isLog) {
      const proof = proofOf(line.proof);
      if (!proof || !(await verifyInclusion(leaf, line.index, now.size, proof, now.root))) {
        add("fail", "entry.inclusion", `entry ${line.index} is not the one in the signed tree`);
        bad++;
      }
    }
    const e = decodeEntry(line.data);
    if (!e) {
      add("fail", "entry.encoding", `entry ${line.index} is not a well-formed entry`);
      bad++;
    } else if (e.seq !== line.index) {
      add("fail", "entry.index", `entry ${line.index} says it is number ${e.seq}`);
      bad++;
    } else {
      const subject = e.item ?? `case:${e.case}`;
      if (!histories.has(subject)) histories.set(subject, []);
      histories.get(subject).push({ e, leaf });
    }
  }
  if (!bad && !isLog) add("pass", "entry.inclusion", `${bundle.entries.length} entries proven to be in the signed tree`);

  if (seen) await checkSeen();
  async function checkSeen() {
    let old;
    try {
      old = await openCheckpoint(seen, key);
    } catch (e) {
      return add("fail", "seen.signature", `the earlier checkpoint: ${e.message}`);
    }
    if (old.size > now.size) {
      return add("fail", "seen.truncated", `you have seen ${old.size} entries, the bundle shows ${now.size}: entries were cut off or the bundle is old`);
    }
    if (old.size === now.size) {
      return check(same(old.root, now.root), "seen.consistent", "same tree as the earlier checkpoint",
        "two different trees of the same size carry this key: the log was forked");
    }
    let proof = null;
    if (isLog) {
      // With every entry at hand, the old root is recomputed instead of proven.
      if (leaves.length === now.size && same(await root(leaves), now.root)) {
        return check(same(await root(leaves.slice(0, old.size)), old.root), "seen.consistent",
          `extends the earlier checkpoint of ${old.size} entries`, "this tree does not extend the earlier checkpoint: the past was rewritten");
      }
    } else {
      const found = bundle.consistency?.find((c) => c.old_size === old.size);
      proof = found ? proofOf(found.proof) : null;
    }
    if (!proof && old.size > 0) return add("fail", "seen.consistent", `no proof that this tree extends the ${old.size} entries you saw`);
    check(await verifyConsistency(old.size, now.size, proof ?? [], old.root, now.root), "seen.consistent",
      `extends the earlier checkpoint of ${old.size} entries`, "this tree does not extend the earlier checkpoint: the past was rewritten");
  }

  // Gaps, refilling after deletion.
  let broken = false;
  for (const [subject, history] of histories) {
    let prev = null;
    for (const [n, { e, leaf }] of history.entries()) {
      if (e.n !== n || e.prev !== prev) {
        add("fail", "history.chain", `history of ${subject} has a gap before entry ${e.seq}`);
        broken = true;
        break;
      }
      prev = hex(leaf);
    }
    const at = history.findIndex(({ e }) => e.event.type === "deleted");
    if (at >= 0 && history.slice(at + 1).some(({ e }) => e.event.file)) {
      add("fail", "history.deleted", `${subject} was filled again after it was deleted`);
      broken = true;
    }
  }
  if (!broken && histories.size) add("pass", "history.chain", `${histories.size} histories without a gap`);

  // Deletions against holds and retention.
  const heldAt = (history, seq) => history.filter(({ e }) => e.seq < seq)
    .reduce((held, { e }) => (e.event.type === "hold_set" ? true : e.event.type === "hold_released" ? false : held), false);
  let deletions = 0, wrong = false;
  for (const [subject, history] of histories) {
    const deletion = history.find(({ e }) => e.event.type === "deleted")?.e;
    if (!deletion) continue;
    deletions++;
    if ((isLog && heldAt(histories.get(`case:${deletion.case}`) ?? [], deletion.seq)) || heldAt(history, deletion.seq)) {
      add("fail", "history.hold", `${subject} was deleted while on legal hold`);
      wrong = true;
    }
    const retention = history.filter(({ e }) => e.seq < deletion.seq && e.event.type === "retention_set").at(-1)?.e.event;
    if (retention && (retention.until === null || retention.until > deletion.time)) {
      add("fail", "history.retention", `${subject} was deleted before its retention ran out`);
      wrong = true;
    }
  }
  if (deletions && !wrong) add("pass", "history.retention", `${deletions} deletions, none under hold or before its time`);

  if (isLog) {
    const all = [...histories.values()].flat().map(({ e }) => e).sort((a, b) => a.seq - b.seq);
    const members = new Map();
    let stranger = false;
    for (const e of all) {
      const { type, user, role, what } = e.event;
      if (type === "access_granted") members.set(JSON.stringify([e.case, user]), role);
      if (type === "access_revoked") members.delete(JSON.stringify([e.case, user]));
      const needs = ["received", "derived", "regions_saved"].includes(type) ? ["lead", "contributor"]
        : type === "exported" ? ["lead"]
        : type === "viewed" && e.item !== null && what !== "history" ? ["lead", "contributor", "viewer"]
        : null;
      if (needs && !needs.includes(members.get(JSON.stringify([e.case, e.actor])))) {
        add("fail", "history.access", `entry ${e.seq}: ${e.actor} had no access to case ${e.case}`);
        stranger = true;
      }
    }
    if (!stranger) add("pass", "history.access", "every file was handled by someone the log had let in");
    check(leaves.length === now.size && same(await root(leaves), now.root), "log.root",
      `all ${leaves.length} entries reproduce the signed root`, `${leaves.length} entries do not reproduce the signed root of ${now.size}`);
  } else {
    const items = bundle.items ?? [];
    let all = items.length > 0;
    for (const { item } of items) {
      const last = histories.get(item)?.at(-1)?.e.event;
      if (last?.type !== "exported" || last.export_id !== bundle.scope.export_id) {
        all = false;
        add("fail", "export.complete", `history of ${item} does not end with this export`);
      }
    }
    if (all) add("pass", "export.complete", "every history runs up to this export");
    else if (!items.length) add("fail", "export.complete", "an export without items");
  }

  const items = bundle.items ?? [];
  for (const name of files.keys()) {
    if (!items.some((i) => i.item === name && i.path)) add("fail", "content.unlisted", `file ${name} is in the bundle but no entry accounts for it`);
  }
  for (const { item: id, path } of items) {
    if (!validId(id) || (path && path !== `content/${id}`)) {
      add("fail", "content.path", `item ${id} has an unsafe name or path`);
      continue;
    }
    const history = histories.get(id);
    const file = fileRecord(history);
    if (!file) {
      add("fail", "content.record", `no entry records the file of ${id}`);
      continue;
    }
    const derived = history.find(({ e }) => e.event.type === "derived")?.e.event;
    if (derived) {
      const source = fileRecord(histories.get(derived.source_item));
      if (!source) add("note", "derived.source", `${id} was made from ${derived.source_item}, which is not part of the bundle`);
      else check(source.root === derived.source_root, "derived.source", `${id} was made from ${derived.source_item}`,
        `${id} names a source file that ${derived.source_item} never held`);
    }
    const deleted = history.some(({ e }) => e.event.type === "deleted");
    const data = files.get(id);
    if (deleted) {
      if (!path && !data) add("note", "content.deleted", `${id} was deleted: its history stays, its content is gone`);
      else add("fail", "content.deleted", `${id} is recorded as deleted but the bundle holds a file`);
    } else if (!data) {
      if (!path) add("note", "content.match", `${id}: file not part of the bundle, not checked`);
      else add("fail", "content.match", `${id}: the file is missing`);
    } else {
      const usable = file.chunk_size >= 1 && file.chunk_size <= 64 << 20;
      const ok = usable && data.length === file.size && hex(await contentRoot(data, file.chunk_size)) === file.root;
      check(ok, "content.match", `${id}: ${data.length} bytes, as recorded`,
        `${id}: the file is not the recorded one (${data.length} bytes, recorded ${file.size})`);
    }
  }
  for (const { item, links = [] } of items) await checkRecording(item, links);

  async function checkRecording(id, links) {
    const capture = histories.get(id)?.find(({ e }) => e.event.type === "received")?.e.event.capture;
    if (!capture) {
      if (links.length) add("fail", "recording.chain", `${id} carries camera links the log knows nothing of`);
      return;
    }
    let camera;
    try {
      camera = await parseKey(capture.camera);
    } catch {
      return add("fail", "recording.camera", "the log names a malformed camera key");
    }
    if (!cameras.length) add("note", "recording.camera", `signed by ${camera.name}, the key the service recorded: give the camera's key to check it`);
    else check(cameras.some((k) => k.trim() === capture.camera), "recording.camera",
      `signed by ${camera.name}, a camera you name`, `signed by ${camera.name}, which is none of your cameras`);
    const chain = { recording: "", hashes: [], bytes: 0, closed: false, head: "" };
    for (const [second, note] of links.entries()) {
      const why = await pushLink(chain, note, camera);
      if (why) return add("fail", "recording.chain", `link ${second} of ${id} ${why}`);
    }
    const seconds = chain.hashes.length - (chain.closed ? 1 : 0);
    if (chain.head !== capture.head || seconds !== capture.seconds || chain.closed !== capture.closed) {
      return add("fail", "recording.chain", `${id} has ${seconds} signed seconds, not the ${capture.seconds} the service received`);
    }
    add("pass", "recording.chain", `${seconds} seconds, each signed and in order`);
    if (!chain.closed) add("note", "recording.closed", `the camera never closed it: ${seconds} seconds are proven, what followed is unknown`);
    const data = files.get(id);
    if (data) {
      const pieces = await pieceHashes(data, links);
      check(data.length === chain.bytes && pieces.length === chain.hashes.length && pieces.every((h, i) => h === chain.hashes[i]),
        "recording.footage", "the file is, second for second, what the camera signed", "the file is not what the camera signed");
    }
  }
  return done();
}
