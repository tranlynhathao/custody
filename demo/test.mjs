// The two verifiers must agree: on the sample bundles and on every altered copy of them,
// the Rust binary and verify.js fail the same checks. Usage: node demo/test.mjs path/to/custody
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, mkdtempSync, readdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { decodeEntry, certificates, verify } from "./verify.js";

const binary = process.argv[2] ?? "target/debug/custody";
const here = new URL(".", import.meta.url).pathname;
const read = (p) => readFileSync(join(here, p), "utf8");
const key = read("sample/log.pub").trim();
const earlier = read("sample/earlier.checkpoint");
const witness = read("sample/witness.pub").trim();

// The forged export holds the same files as the honest one.
const contentOf = (folder) => (folder === "sample-rebuilt" ? "sample" : folder);
const load = (folder) => {
  const dir = join(here, contentOf(folder), "content");
  const names = existsSync(dir) ? readdirSync(dir) : [];
  return {
    bundle: JSON.parse(read(`${folder}/bundle.json`)),
    files: new Map(names.map((n) => [n, Uint8Array.from(readFileSync(join(dir, n)))])),
  };
};

const lineOf = (b, type) => b.entries.findIndex((e) => decodeEntry(e.data)?.event.type === type);
const edit = (b, type, from, to) => {
  const line = b.entries[lineOf(b, type)];
  line.data = line.data.replace(from, to);
};

const cases = {
  untouched: () => {},
  "one byte of a file": (s) => s.files.size && (s.files.values().next().value[1000] ^= 1),
  "a file removed": (s) => s.files.delete(s.files.keys().next().value),
  "an extra file": (s) => s.files.set("extra", Uint8Array.of(1)),
  "an edited actor": (s) => edit(s.bundle, "received", /"actor":"[^"]+"/, '"actor":"mallory"'),
  "an added field": (s) => edit(s.bundle, "received", /}$/, ',"note":1}'),
  "a removed entry": (s) => s.bundle.entries.splice(lineOf(s.bundle, "received"), 1),
  "a dropped last entry": (s) => s.bundle.entries.pop(),
  "swapped entries": (s) => s.bundle.entries.reverse(),
  // The first signature line is the log's; the witness signs below it.
  "a wrong signature": (s) => (s.bundle.checkpoint = s.bundle.checkpoint.replace(/^(\u2014 \S+ .{20}).{8}/m, "$1AAAAAAAA")),
  "a different export id": (s) => s.bundle.scope.kind === "export" && (s.bundle.scope.export_id = "other"),
  "an unsafe path": (s) => s.bundle.items?.[0] && (s.bundle.items[0].path = "content/../x"),
  "the cosignature removed": (s) => (s.bundle.checkpoint = s.bundle.checkpoint.replace(/\u2014 witness\S* \S+\n/, "")),
  "a cosignature altered": (s) => (s.bundle.checkpoint = s.bundle.checkpoint.replace(/(\u2014 witness\S* .{40})./, "$1!")),
  "an earlier checkpoint": (s) => (s.seen = earlier),
  "an earlier checkpoint, proof removed": (s) => {
    s.seen = earlier;
    s.bundle.consistency = [];
  },
};

let compared = 0;
for (const folder of ["sample", "sample-log", "sample-rebuilt"]) {
  for (const [name, alter] of Object.entries(cases)) {
    const state = load(folder);
    alter(state);
    const dir = mkdtempSync(join(tmpdir(), "custody-"));
    cpSync(join(here, contentOf(folder)), dir, { recursive: true });
    execFileSync("find", [dir, "-path", "*/content/*", "-delete"]);
    writeFileSync(join(dir, "bundle.json"), JSON.stringify(state.bundle));
    if (state.files.size) execFileSync("mkdir", ["-p", join(dir, "content")]);
    for (const [file, data] of state.files) writeFileSync(join(dir, "content", file), data);
    const args = ["verify", dir, "--json", "--key", key, "--witness", witness];
    if (state.seen) {
      writeFileSync(join(dir, "seen"), state.seen);
      args.push("--seen", join(dir, "seen"));
    }
    const run = spawnSync(binary, args, { encoding: "utf8" });
    assert.ok(run.status === 0 || run.status === 1, `${folder}, ${name}: ${run.stderr}`);
    const failed = (findings) => [...new Set(findings.filter((f) => f.status === "fail").map((f) => f.check))].sort();
    const rust = failed(JSON.parse(run.stdout).findings);
    const js = failed((await verify(state.bundle, state.files, { pinnedKey: key, seen: state.seen, witnesses: [witness] })).findings);
    assert.deepEqual(js, rust, `${folder}, ${name}`);
    // Only the witness tells the forged export from an honest one.
    if (name === "untouched") assert.deepEqual(rust, folder === "sample-rebuilt" ? ["checkpoint.witnessed"] : [], `${folder}`);
    else if (name !== "a different export id" && name !== "an unsafe path" && !name.startsWith("an earlier")) {
      assert.ok(rust.length || (folder === "sample-log" && name.includes("file")), `${folder}, ${name}: nothing failed`);
    }
    compared++;
  }
}
// With a quorum, a witness that never signed is allowed for, and one signature is not two.
const material = /^[^+]+\+[0-9a-f]{8}\+(.+)$/.exec(witness)[1];
const name = "witness.example/away";
const id = createHash("sha256").update(`${name}\n`).update(Buffer.from(material, "base64")).digest("hex").slice(0, 8);
const stranger = `${name}+${id}+${material}`;
for (const [quorum, expected] of [[1, []], [2, ["checkpoint.witnessed"]]]) {
  const state = load("sample");
  const dir = join(here, "sample");
  const run = spawnSync(binary, ["verify", dir, "--json", "--key", key, "--witness", witness, "--witness", stranger, "--quorum", String(quorum)], { encoding: "utf8" });
  const failed = (findings) => [...new Set(findings.filter((f) => f.status === "fail").map((f) => f.check))].sort();
  const js = await verify(state.bundle, state.files, { pinnedKey: key, witnesses: [witness, stranger], quorum });
  assert.deepEqual(failed(js.findings), failed(JSON.parse(run.stdout).findings), `quorum ${quorum}`);
  compared++;
}
// The recording that was signed by a camera while it was made, and ways to falsify it.
const cameraKey = read("sample-camera/camera.pub").trim();
const cameraLogKey = read("sample-camera/log.pub").trim();
const cameraWitness = read("sample-camera/witness.pub").trim();
const makerFile = join(here, "sample-camera/tpm-maker.pem");
const otherMaker = join(here, "../crates/custody-core/tests/data/other.pem");
const linksOf = (b) => b.items[0].links;
const recordings = {
  untouched: () => {},
  "one byte of one second": (s) => (s.files.values().next().value[200_000] ^= 1),
  "bytes added at the end": (s) => {
    const [id, data] = s.files.entries().next().value;
    s.files.set(id, new Uint8Array([...data, 1, 2, 3]));
  },
  "a second dropped": (s) => linksOf(s.bundle).splice(3, 1),
  "two seconds swapped": (s) => ([linksOf(s.bundle)[2], linksOf(s.bundle)[3]] = [linksOf(s.bundle)[3], linksOf(s.bundle)[2]]),
  "the end cut off": (s) => linksOf(s.bundle).splice(5),
  "no closing link": (s) => linksOf(s.bundle).pop(),
  "a link altered": (s) => (linksOf(s.bundle)[1] = linksOf(s.bundle)[1].replace(/"time_ms":\d/, '"time_ms":9')),
  "no links": (s) => (s.bundle.items[0].links = []),
  "another camera named": (s) => (s.cameras = [cameraWitness]),
  "no camera named": (s) => (s.cameras = []),
  "no maker named": (s) => (s.maker = null),
  "another maker": (s) => (s.maker = otherMaker),
  "no witness named": (s) => (s.witnesses = []),
  "nothing heard": (s) => (s.heard = []),
  "heard from beyond the end": (s) => linksOf(s.bundle).splice(4),
  "heard from another camera": (s) => (s.heard = [s.heard[0].replace(/"seq":\d/, '"seq":1')]),
};
for (const [name, alter] of Object.entries(recordings)) {
  const state = { ...load("sample-camera"), cameras: [cameraKey], maker: makerFile, witnesses: [cameraWitness], heard: [read("sample-camera/heard.link")] };
  alter(state);
  const dir = mkdtempSync(join(tmpdir(), "custody-"));
  writeFileSync(join(dir, "bundle.json"), JSON.stringify(state.bundle));
  execFileSync("mkdir", ["-p", join(dir, "content")]);
  for (const [file, data] of state.files) writeFileSync(join(dir, "content", file), data);
  const heard = state.heard.flatMap((note, i) => {
    writeFileSync(join(dir, `heard-${i}`), note);
    return ["--heard", join(dir, `heard-${i}`)];
  });
  const args = ["verify", dir, "--json", "--key", cameraLogKey, ...heard, ...state.witnesses.flatMap((w) => ["--witness", w]),
    ...state.cameras.flatMap((k) => ["--camera", k]), ...(state.maker ? ["--tpm-ca", state.maker] : [])];
  const run = spawnSync(binary, args, { encoding: "utf8" });
  assert.ok(run.status === 0 || run.status === 1, `recording, ${name}: ${run.stderr}`);
  const failed = (findings) => [...new Set(findings.filter((f) => f.status === "fail").map((f) => f.check))].sort();
  const report = JSON.parse(run.stdout);
  const rust = failed(report.findings);
  const tpmMakers = state.maker ? certificates(readFileSync(state.maker, "utf8")) : [];
  const js = await verify(state.bundle, state.files, { pinnedKey: cameraLogKey, witnesses: state.witnesses, cameras: state.cameras, tpmMakers, heard: state.heard });
  assert.deepEqual(failed(js.findings), rust, `recording, ${name}`);
  // What is only noted must match too: a chip nobody vouches for is not a pass in either.
  const chip = (findings) => findings.filter((f) => ["recording.tpm", "recording.clock", "recording.heard"].includes(f.check)).map((f) => `${f.check} ${f.status}`);
  assert.deepEqual(chip(js.findings), chip(report.findings), `recording, ${name}`);
  const passes = ["untouched", "no camera named", "no maker named", "no witness named", "nothing heard"].includes(name);
  assert.equal(rust.length === 0, passes, `recording, ${name}: ${rust}`);
  compared++;
}
console.log(`${compared} bundles: both verifiers agree`);
