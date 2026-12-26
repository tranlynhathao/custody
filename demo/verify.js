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
  const id = verifier.tpm ? verifier.id : await keyId(verifier.name, kind, verifier.raw);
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
  camera_enrolled: { camera: str, ek_certificate_sha256: str },
};
// What a camera signed goes with a file that was received, and with nothing else.
const CAPTURE = { camera: str, head: str, seconds: uint, closed: (v) => typeof v === "boolean" };
const READING = { time_ms: uint, clock: uint, resets: uint };
const strings = (v) => Array.isArray(v) && v.every(str);
const TPM = { ek_certificate: str, attestation_key: str, camera_key: str, certify: str, signature: str, witnessed: strings, before: READING };
const captureShape = (c) => (c && "tpm" in c ? { ...CAPTURE, tpm: TPM } : CAPTURE);
const eventShape = (e) => ({ type: str, ...EVENTS[e.type], ...(e.type === "received" && "capture" in e ? { capture: captureShape(e.capture) } : {}) });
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

// The signature type of a TPM's time attestation: 0xff and a name, as C2SP signed note allows.
const TPM_TYPE = Uint8Array.of(0xff, ...text.encode("tpm2-time/v1\n"));
const ecdsa = { name: "ECDSA", namedCurve: "P-256" };
const p256 = (point) => crypto.subtle.importKey("raw", point, ecdsa, false, ["verify"]);
const signedP256 = async (key, signature, message) =>
  signature.length === 64 && crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, signature, message);

/** A camera's key: one kept as a file (Ed25519) or one inside a TPM (ECDSA P-256). */
export async function parseCameraKey(encoded) {
  const [name, id, ...rest] = encoded.trim().split("+");
  const data = b64(rest.join("+"));
  if (data[0] !== 0xff) return parseKey(encoded);
  const point = data.slice(TPM_TYPE.length);
  const hash = await sha256(text.encode(name), Uint8Array.of(10), data);
  if (!name || /\s/.test(name) || point.length !== 65 || !same(data.slice(0, TPM_TYPE.length), TPM_TYPE) || id !== hex(hash.slice(0, 4))) {
    throw new Error("malformed verifier key");
  }
  return { tpm: true, name, point, encoded: encoded.trim(), id: hash.slice(0, 4), key: await p256(point) };
}

/** Reads the fields a TPM writes; every method throws past the end. */
function reader(bytes) {
  let at = 0;
  const take = (n) => {
    if (at + n > bytes.length) throw new Error("cut short");
    return bytes.subarray(at, (at += n));
  };
  const number = (n) => Number(take(n).reduce((v, b) => (v << 8n) | BigInt(b), 0n));
  return {
    u8: () => number(1),
    u16: () => number(2),
    u32: () => number(4),
    u64: () => number(8),
    sized: () => take(number(2)),
    expect: (value) => {
      if (number(2) !== value) throw new Error("not the kind expected");
    },
    end: () => at === bytes.length,
  };
}

function clockOf(r) {
  const clock = { clock: r.u64(), resets: r.u32(), restarts: r.u32() };
  const safe = r.u8();
  if (safe > 1) throw new Error("not a clock");
  return { ...clock, safe: safe === 1 };
}

/** A TPMS_ATTEST: the time, or that a key is in the same TPM. */
function attestOf(bytes) {
  const r = reader(bytes);
  if (r.u32() !== 0xff544347) throw new Error("not made by a TPM");
  const kind = r.u16();
  r.sized();
  const extra = r.sized();
  const clock = clockOf(r);
  r.u64();
  let certified;
  if (kind === 0x8017) {
    certified = r.sized();
    r.sized();
  } else if (kind === 0x8019) {
    r.u64();
    clockOf(r);
    r.u64();
  } else throw new Error("not an attestation used here");
  if (!r.end()) throw new Error("longer than it should be");
  return { extra, clock, certified };
}

/** The public area of an ECDSA P-256 key, and whether it can leave its TPM. */
function publicOf(area) {
  const r = reader(area);
  r.expect(0x23);
  r.expect(0x0b);
  const attributes = r.u32();
  r.sized();
  r.expect(0x10);
  r.expect(0x18);
  r.expect(0x0b);
  r.expect(3);
  r.expect(0x10);
  const [x, y] = [r.sized(), r.sized()];
  if (x.length > 32 || y.length > 32 || !r.end()) throw new Error("not a public area");
  const point = new Uint8Array(65);
  point[0] = 4;
  point.set(x, 33 - x.length);
  point.set(y, 65 - y.length);
  // fixedTPM, fixedParent, sensitiveDataOrigin, restricted, sign; never decrypt.
  const wanted = 0x50032;
  return { point, stays: (attributes & wanted) === wanted && !(attributes & 0x20000) };
}

/** The text of a link and the TPM's clock beside it, if the camera signed; otherwise null. */
async function openSigned(note, camera) {
  if (!camera.tpm) {
    const { signed, data } = await signatureOf(note, camera, LOG);
    return (await crypto.subtle.verify("Ed25519", camera.key, data, text.encode(signed))) ? { signed } : null;
  }
  const { signed, data } = await signatureOf(note, camera, null);
  const length = (data[0] << 8) | data[1];
  const [attest, signature] = [data.slice(2, 2 + length), data.slice(2 + length)];
  if (attest.length !== length || !(await signedP256(camera.key, signature, attest))) return null;
  const { extra, clock, certified } = attestOf(attest);
  return !certified && same(extra, await sha256(text.encode(signed))) ? { signed, clock } : null;
}

/** A link is a note signed by the camera, in one exact encoding. Null for anything else. */
export async function openLink(note, camera) {
  try {
    const opened = await openSigned(note, camera);
    if (!opened) return null;
    const { signed, clock } = opened;
    if (!signed.startsWith(CAMERA) || !signed.endsWith("\n")) return null;
    const line = signed.slice(CAMERA.length, -1);
    const link = JSON.parse(line);
    return shaped(link, LINK) && JSON.stringify(link) === line ? { ...link, clock } : null;
  } catch {
    return null;
  }
}

const SLACK_MS = 2000;

/** Why two readings in one recording cannot both be true, if they cannot. */
function apart([then, a], [now, b]) {
  if (a.resets !== b.resets || a.restarts !== b.restarts || b.clock < a.clock) return "the TPM started again in the middle of the recording";
  const [wall, chip] = [now - then, b.clock - a.clock];
  return Math.abs(wall - chip) > SLACK_MS + Math.floor(chip / 100) * 15
    ? `the camera's clock moved ${Math.trunc(wall / 1000)} s while its TPM counted ${Math.trunc(chip / 1000)} s` : null;
}

/** What a reading says against an earlier one: kept, turned back, or (the TPM's clock being
 * behind, after a loss of power or a clearing) not to be compared. */
function since(earlier, now) {
  if (now.clock < earlier.clock) return { unknown: true };
  const passed = now.clock - earlier.clock;
  const atLeast = earlier.time_ms + passed - Math.floor(passed / 100) * 15;
  return now.time_ms + SLACK_MS < atLeast
    ? { back: `the camera's clock was turned back by at least ${Math.floor((atLeast - now.time_ms) / 1000)} s since the service last saw it` }
    : { kept: true };
}

// ---- The maker's certificate ----

/** One DER value: its tag, contents, the whole of it and what follows. */
function der(data) {
  let [tag, length] = [data[0], data[1]];
  let at = 2;
  if (length & 0x80) {
    const digits = length & 0x7f;
    if (!digits || digits > 3) throw new Error("not DER");
    length = 0;
    for (let i = 0; i < digits; i++) length = (length << 8) | data[at++];
  }
  if (length === undefined || at + length > data.length) throw new Error("not DER");
  return { tag, contents: data.subarray(at, at + length), whole: data.subarray(0, at + length), rest: data.subarray(at + length) };
}

const tagged = (data, tag) => {
  const value = der(data);
  if (value.tag !== tag) throw new Error("not the certificate expected");
  return value;
};
const RSA_SHA256 = Uint8Array.of(0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b);

function certificateOf(data) {
  const outer = tagged(data, 0x30);
  const body = tagged(outer.contents, 0x30);
  const algorithm = tagged(body.rest, 0x30);
  const bits = tagged(algorithm.rest, 3).contents;
  const first = der(body.contents);
  let rest = first.rest;
  for (let i = 0; i < (first.tag === 0xa0 ? 5 : 4); i++) rest = der(rest).rest;
  return { signed: body.whole, algorithm: tagged(algorithm.contents, 6).contents, signature: bits.subarray(1), publicKey: tagged(rest, 0x30).whole };
}

/** The certificates of a PEM file. */
export const certificates = (pem) => pem.split("-----BEGIN CERTIFICATE-----").slice(1).map((block) => b64(block.split("-----END")[0].replace(/\s/g, "")));

async function signedBy(certificate, issuer) {
  try {
    const made = certificateOf(certificate);
    const key = await crypto.subtle.importKey("spki", certificateOf(issuer).publicKey, { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" }, false, ["verify"]);
    return same(made.algorithm, RSA_SHA256) && (await crypto.subtle.verify("RSASSA-PKCS1-v1_5", key, made.signature, made.signed));
  } catch {
    return false;
  }
}

/** The name of the first of these witnesses that signed that it tried this camera's chip. */
async function vouched(statements, witnesses, encoded, certificate) {
  const expected = `custody-chip/v1\n${encoded}\n${hex(await sha256(certificate))}\n`;
  for (const key of witnesses) {
    let witness;
    try {
      witness = await parseKey(key, WITNESS);
    } catch {
      continue;
    }
    for (const statement of statements) {
      try {
        const { signed, data } = await signatureOf(statement, witness, WITNESS);
        if (signed === expected && (await crypto.subtle.verify("Ed25519", witness.key, data, text.encode(signed)))) return witness.name;
      } catch {
        // Not this witness's.
      }
    }
  }
  return null;
}

/** The endorsement certificate, if the evidence shows that `camera` cannot leave its TPM. */
async function certifiedBy(evidence, camera) {
  try {
    const [certificate, attestation, key, certify, signature] =
      ["ek_certificate", "attestation_key", "camera_key", "certify", "signature"].map((f) => b64(evidence[f]));
    const [attester, held, statement] = [publicOf(attestation), publicOf(key), attestOf(certify)];
    const name = Uint8Array.of(0, 0x0b, ...(await sha256(key)));
    const sound = attester.stays && held.stays && same(held.point, camera.point) && !!statement.certified &&
      same(statement.certified, name) && (await signedP256(await p256(attester.point), signature, certify));
    return sound ? certificate : null;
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
  if (link.clock) {
    chain.first ??= { time_ms: link.time_ms, clock: link.clock.clock, resets: link.clock.resets };
    chain.unsafe ||= !link.clock.safe;
    if (!chain.wrong && chain.newest) chain.wrong = apart(chain.newest, [link.time_ms, link.clock]);
    chain.newest = [link.time_ms, link.clock];
  }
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
export async function verify(bundle, files, { pinnedKey, seen, witnesses = [], quorum, cameras = [], tpmMakers = [], heard = [] } = {}) {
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
  await checkHeard();

  // A recording cut short before it reached the log looks like one the camera did not finish,
  // unless someone else holds a link from beyond the cut.
  async function checkHeard() {
    const recorded = [];
    for (const { item, links = [] } of items) {
      const capture = histories.get(item)?.find(({ e }) => e.event.type === "received")?.e.event.capture;
      if (!capture) continue;
      try {
        recorded.push({ item, links, camera: await parseCameraKey(capture.camera) });
      } catch {
        // Said by the camera check.
      }
    }
    if (!heard.length) {
      if (recorded.length) add("note", "recording.heard", "nothing the camera sent elsewhere is given: its newest seconds could be missing unseen");
      return;
    }
    for (const note of heard) {
      const signed = [];
      for (const r of recorded) {
        const link = await openLink(note, r.camera);
        if (link) signed.push({ ...r, link });
      }
      if (!signed.length) {
        add("fail", "recording.heard", "a link that was heard is signed by no camera of this bundle");
        continue;
      }
      const { link } = signed[0];
      const seconds = link.seq + (link.last ? 0 : 1);
      const here = signed.find((r) => r.links[link.seq] === note);
      if (here) add("pass", "recording.heard", `${here.item} has every second up to ${seconds}, the newest that was heard`);
      else add("fail", "recording.heard", `the camera signed ${seconds} seconds of recording ${link.recording}, and this bundle does not have them as heard`);
    }
  }

  async function checkRecording(id, links) {
    const capture = histories.get(id)?.find(({ e }) => e.event.type === "received")?.e.event.capture;
    if (!capture) {
      if (links.length) add("fail", "recording.chain", `${id} carries camera links the log knows nothing of`);
      return;
    }
    let camera;
    try {
      camera = await parseCameraKey(capture.camera);
    } catch {
      return add("fail", "recording.camera", "the log names a malformed camera key");
    }
    const kind = camera.tpm ? "a key held in a TPM" : "a key kept as a file";
    if (!cameras.length) add("note", "recording.camera", `signed by ${camera.name}, ${kind}, as the service recorded: give the camera's key to check it`);
    else check(cameras.some((k) => k.trim() === capture.camera), "recording.camera",
      `signed by ${camera.name}, ${kind}, a camera you name`, `signed by ${camera.name}, which is none of your cameras`);
    if (camera.tpm) {
      const certificate = capture.tpm ? await certifiedBy(capture.tpm, camera) : null;
      if (!certificate) add("fail", "recording.tpm", "nothing shows that the camera's key is in a TPM");
      else {
        let trusted = !tpmMakers.length;
        for (const maker of tpmMakers) trusted ||= await signedBy(certificate, maker);
        const witness = trusted && (await vouched(capture.tpm.witnessed, witnesses, camera.encoded, certificate));
        if (!trusted) add("fail", "recording.tpm", "the TPM's certificate is not signed by a maker you name");
        else if (witness) add("pass", "recording.tpm", `a key that cannot leave its TPM: ${witness} tried the chip itself`);
        else add("note", "recording.tpm", "certified as held in a TPM, but that the service tried the chip is its own word: no witness you name did");
      }
    }
    const chain = { recording: "", hashes: [], bytes: 0, closed: false, head: "", first: null, newest: null, wrong: null, unsafe: false };
    for (const [second, note] of links.entries()) {
      const why = await pushLink(chain, note, camera);
      if (why) return add("fail", "recording.chain", `link ${second} of ${id} ${why}`);
    }
    const seconds = chain.hashes.length - (chain.closed ? 1 : 0);
    if (chain.head !== capture.head || seconds !== capture.seconds || chain.closed !== capture.closed) {
      return add("fail", "recording.chain", `${id} has ${seconds} signed seconds, not the ${capture.seconds} the service received`);
    }
    add("pass", "recording.chain", `${seconds} seconds, each signed and in order`);
    if (camera.tpm && chain.first) {
      const before = capture.tpm ? since(capture.tpm.before, chain.first) : {};
      const wrong = chain.wrong ?? before.back;
      if (wrong) add("fail", "recording.clock", wrong);
      else if (chain.unsafe) add("note", "recording.clock", "the TPM had lost power without warning: its clock cannot vouch for the time");
      else if (before.kept) add("pass", "recording.clock", "the camera's clock kept with its TPM's");
      else add("note", "recording.clock", "the TPM's clock is behind what was last seen of it: the time cannot be checked");
    }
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
