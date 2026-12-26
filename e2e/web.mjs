// The web application in a real browser: an upload carries on after the page is reloaded, an area
// to hide can be drawn, moved and resized by dragging on the picture, and a stretch of sound picked
// by dragging on its curve is silent in the hidden copy.
// Usage: E2E_DATABASE_URL=postgres://... node web.mjs path/to/custody-server   (an empty database)
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const server = resolve(process.argv[2] ?? join(root, "target/debug/custody-server"));
const database = process.env.E2E_DATABASE_URL;
assert.ok(database, "E2E_DATABASE_URL names an empty database");

const work = mkdtempSync(join(tmpdir(), "custody-e2e-"));
const data = join(work, "data");
const base = "http://127.0.0.1:8231";
const PIECE = 4 << 20;

const token = (user, role) =>
  execFileSync(server, ["dev-token", "--data", data, "--user", user, ...(role ? ["--role", role] : [])])
    .toString()
    .trim();

async function api(who, path, options = {}) {
  const headers = { Authorization: `Bearer ${who}`, ...options.headers };
  if (options.json) {
    headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(options.json);
  }
  const response = await fetch(base + path, { ...options, headers });
  assert.ok(response.ok, `${options.method ?? "GET"} ${path}: ${response.status}`);
  return response;
}

let service;
let browser;
let sam;
let olga;
let log = "";

before(async () => {
  service = spawn(server, ["serve", "--listen", "127.0.0.1:8231", "--database-url", database,
    "--data", data, "--store", join(work, "store")], { stdio: ["ignore", "pipe", "pipe"] });
  service.stdout.on("data", (d) => (log += d));
  service.stderr.on("data", (d) => (log += d));
  for (let i = 0; ; i++) {
    if (await fetch(`${base}/health`).then((r) => r.ok, () => false)) break;
    assert.ok(i < 300 && service.exitCode === null, `the service did not start:\n${log}`);
    await new Promise((r) => setTimeout(r, 200));
  }
  sam = token("sam", "supervisor");
  olga = token("olga");
  await api(sam, "/api/cases", { method: "POST", json: { id: "e2e", kind: "incident", title: "browser test" } });
  await api(sam, "/api/cases/e2e/members/olga", { method: "PUT", json: { role: "contributor" } });
  // E2E_CHROMIUM points at a browser that is already installed, instead of the one Playwright fetches.
  browser = await chromium.launch({ executablePath: process.env.E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
  service?.kill();
});

/** A signed-in page that fails the test on any error in its console. */
async function open(who) {
  const context = await browser.newContext({ viewport: { width: 1200, height: 900 } });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("console", (m) => m.type() === "error" && errors.push(m.text()));
  await page.goto(base);
  await page.getByLabel("Access token").fill(who);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Cases" }).waitFor();
  return { context, page, errors };
}

async function until(what, ready) {
  for (let i = 0; i < 3000; i++) {
    const found = await ready();
    if (found) return found;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail(`${what} did not happen`);
}

const jobDone = (item, kind) => until(`the ${kind} job`, async () => {
  const jobs = await (await api(olga, `/api/items/${item}/jobs`)).json();
  assert.ok(!jobs.some((j) => j.status === "failed"), JSON.stringify(jobs));
  return jobs.find((j) => j.kind === kind && j.status === "done");
});

/** Uploads through the API and waits for the preview. */
async function uploadVideo(name, footage) {
  const b64 = (s) => Buffer.from(s).toString("base64");
  const tus = { "Tus-Resumable": "1.0.0" };
  const made = await api(olga, "/uploads", {
    method: "POST",
    headers: { ...tus, "Upload-Length": String(footage.length), "Upload-Metadata": `case ${b64("e2e")},filename ${b64(name)},filetype ${b64("video/mp4")}` },
  });
  const location = made.headers.get("location");
  await api(olga, location, { method: "PATCH", headers: { ...tus, "Upload-Offset": "0", "Content-Type": "application/offset+octet-stream" }, body: footage });
  const item = location.split("/").pop();
  await jobDone(item, "preview");
  return item;
}

/** The first sound track as 16-bit mono samples at 48 kHz, decoded by ffmpeg. */
function samples(file) {
  const out = execFileSync("ffmpeg", ["-loglevel", "error", "-i", file, "-map", "0:a:0", "-f", "s16le", "-ac", "1", "-ar", "48000", "pipe:1"], { maxBuffer: 1 << 26 });
  return new Int16Array(out.buffer, out.byteOffset, out.length / 2);
}

test("an upload carries on where it was after the page is reloaded", async () => {
  const file = join(work, "long recording.bin");
  const content = randomBytes(2 * PIECE + 12345);
  writeFileSync(file, content);
  const { context, page, errors } = await open(olga);
  await page.goto(`${base}/#/case/e2e`);

  // The first piece arrives; the second is held so that the reload interrupts it.
  let pieces = 0;
  let held;
  const interrupted = new Promise((r) => (held = r));
  await page.route("**/uploads/*", async (route) => {
    if (route.request().method() !== "PATCH" || ++pieces === 1) return route.continue();
    held();
  });
  await page.getByLabel("file to upload").setInputFiles(file);
  await page.getByRole("button", { name: "Upload", exact: true }).click();
  await interrupted;
  // Reload while the request is still held: removing the route first would let it through.
  await page.reload();
  await page.unroute("**/uploads/*");
  await page.getByText(/long recording\.bin: 4\d % had arrived/).waitFor();

  const offsets = [];
  page.on("request", (r) => r.method() === "PATCH" && offsets.push(r.headers()["upload-offset"]));
  await page.getByLabel("file to upload").setInputFiles(file);
  await page.getByRole("button", { name: "Upload", exact: true }).click();
  await page.getByRole("link", { name: "long recording.bin" }).waitFor();
  // Nothing already there was sent again.
  assert.deepEqual(offsets, [String(PIECE), String(2 * PIECE)]);
  assert.equal(await page.getByText("had arrived").count(), 0);

  const item = (await page.getByRole("link", { name: "long recording.bin" }).getAttribute("href")).split("/").pop();
  const stored = Buffer.from(await (await api(olga, `/api/items/${item}/content`)).arrayBuffer());
  const digest = (b) => createHash("sha256").update(b).digest("hex");
  assert.equal(digest(stored), digest(content));
  // The interrupted request is the only thing that may be reported.
  assert.deepEqual(errors.filter((e) => !e.includes("Failed to load resource")), []);
  await context.close();
});

test("an area is drawn, moved and resized by dragging, then saved", async () => {
  const item = await uploadVideo("park.mp4", readFileSync(join(root, "demo/footage/park.mp4")));

  const { context, page, errors } = await open(olga);
  await page.goto(`${base}/#/item/${item}`);
  await page.waitForFunction(() => document.querySelector("video")?.readyState >= 2);
  const layer = page.locator(".layer");
  await layer.scrollIntoViewIfNeeded();
  const drag = async (from, to) => {
    const at = await layer.boundingBox();
    const point = ([x, y]) => [at.x + x * at.width, at.y + y * at.height];
    await page.mouse.move(...point(from));
    await page.mouse.down();
    await page.mouse.move(...point(to), { steps: 8 });
    await page.mouse.up();
  };
  const save = page.getByRole("button", { name: "Save reviewed areas" });
  assert.ok(await save.isDisabled());

  await drag([0.2, 0.2], [0.4, 0.5]); // draw
  await page.getByRole("button", { name: "area 1", exact: true }).waitFor();
  await drag([0.3, 0.35], [0.5, 0.45]); // move by (0.2, 0.1)
  // The handle is on the corner of the box as it is shown, which includes the margin.
  const handle = await page.locator(".box i").boundingBox();
  const frame = await layer.boundingBox();
  const corner = [(handle.x + handle.width / 2 - frame.x) / frame.width, (handle.y + handle.height / 2 - frame.y) / frame.height];
  await drag(corner, [corner[0] + 0.1, corner[1] + 0.05]); // wider by 0.1, taller by 0.05

  await save.click();
  await page.getByText("Reviewed areas saved and recorded").waitFor();
  const { reviewed } = await (await api(olga, `/api/items/${item}/regions`)).json();
  assert.equal(reviewed.tracks.length, 1);
  assert.equal(reviewed.tracks[0].on, true);
  const [key] = reviewed.tracks[0].keys;
  for (const [name, expected] of Object.entries({ t: 0, x: 0.4, y: 0.3, w: 0.3, h: 0.35 })) {
    assert.ok(Math.abs(key[name] - expected) < 0.01, `${name} is ${key[name]}, expected ${expected}`);
  }
  assert.ok(await page.getByRole("button", { name: "Make hidden copy" }).isEnabled());
  assert.deepEqual(errors, []);
  await context.close();
});

test("a word pressed in what is said takes its stretch of sound out", async () => {
  const scratch = mkdtempSync(join(tmpdir(), "custody-speech-"));
  const [voice, video] = [join(scratch, "voice.wav"), join(scratch, "call.mp4")];
  execFileSync("espeak-ng", ["-s", "140", "-w", voice, "Please call me back at five five five, zero one three four, thank you."]);
  execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=10:duration=8", "-i", voice,
    "-c:a", "aac", "-pix_fmt", "yuv420p", "-y", video]);
  const item = await uploadVideo("call.mp4", readFileSync(video));

  const { context, page, errors } = await open(olga);
  await page.goto(`${base}/#/item/${item}`);
  await page.getByRole("button", { name: "Write out what is said" }).click();
  const suggested = page.locator(".word.suggested").first();
  await suggested.waitFor({ timeout: 600_000 });
  await suggested.click();
  await page.getByLabel("start of stretch 1 in seconds").waitFor();
  assert.equal(await suggested.getAttribute("aria-pressed"), "true");
  await page.getByRole("button", { name: /^Take out all \d+ suggested$/ }).or(suggested).first().waitFor();
  await page.getByRole("button", { name: "Save reviewed areas" }).click();
  await page.getByText("Reviewed areas saved and recorded").waitFor();
  const { reviewed } = await (await api(olga, `/api/items/${item}/regions`)).json();
  const { words } = await (await api(olga, `/api/items/${item}/transcript`)).json();
  const [span] = reviewed.sound;
  // The stretch holds a word that was said, with its margin.
  assert.ok(words.some((w) => Math.abs(span.from - Math.max(0, w.from - 0.3)) < 0.02), JSON.stringify({ span, words }));
  assert.deepEqual(errors, []);
  await context.close();
});

test("heads are found, and a stretch of sound picked on the curve is silent in the hidden copy", async () => {
  const scratch = mkdtempSync(join(tmpdir(), "custody-sound-"));
  const source = join(scratch, "talk.mp4");
  // The demo footage with a tone that swells and dies like talk.
  execFileSync("ffmpeg", ["-loglevel", "error", "-i", join(root, "demo/footage/park.mp4"), "-f", "lavfi", "-i",
    "aevalsrc=sin(2*PI*440*t)*(0.15+0.6*abs(sin(2*PI*1.3*t)*sin(2*PI*0.35*t))):s=48000:d=8",
    "-c:v", "copy", "-c:a", "aac", "-shortest", "-y", source]);
  const item = await uploadVideo("talk.mp4", readFileSync(source));
  await api(olga, `/api/items/${item}/detect`, { method: "POST" });
  await jobDone(item, "detect");
  const { found } = await (await api(olga, `/api/items/${item}/regions`)).json();
  assert.ok(found.tracks.filter((t) => t.person).length >= 3, "the people are found");

  const { context, page, errors } = await open(olga);
  await page.goto(`${base}/#/item/${item}`);
  const wave = page.locator(".wave");
  await wave.locator("path").waitFor({ state: "attached" });
  await wave.scrollIntoViewIfNeeded();
  const at = await wave.boundingBox();
  await page.mouse.move(at.x + at.width * 0.25, at.y + at.height / 2);
  await page.mouse.down();
  await page.mouse.move(at.x + at.width * 0.625, at.y + at.height / 2, { steps: 8 });
  await page.mouse.up();
  await page.getByLabel("start of stretch 1 in seconds").waitFor();
  await page.getByRole("button", { name: "Save reviewed areas" }).click();
  await page.getByText("Reviewed areas saved and recorded").waitFor();
  const { reviewed } = await (await api(olga, `/api/items/${item}/regions`)).json();
  const [span] = reviewed.sound;
  assert.ok(Math.abs(span.from - 2) < 0.1 && Math.abs(span.to - 5) < 0.1, JSON.stringify(span));

  await page.getByRole("button", { name: "Make hidden copy" }).click();
  const { result_item } = await jobDone(item, "render");
  const copy = join(scratch, "copy.mp4");
  writeFileSync(copy, Buffer.from(await (await api(olga, `/api/items/${result_item}/content`)).arrayBuffer()));
  const heard = samples(copy);
  const [from, to] = [Math.floor(span.from * 48000), Math.ceil(span.to * 48000)];
  assert.ok(heard.length >= 7 * 48000);
  assert.equal(heard.subarray(from, to).findIndex((s) => s !== 0), -1, "a sample inside the stretch is not silent");
  // The tone is still there on both sides.
  const loudest = (part) => part.reduce((m, s) => Math.max(m, Math.abs(s)), 0);
  assert.ok(loudest(heard.subarray(0, from)) > 2000 && loudest(heard.subarray(to, 7 * 48000)) > 2000);

  // The log grows while the page is checking it, as it does when others are at work.
  await page.route("**/api/log/consistency*", async (route) => {
    await api(olga, `/api/items/${item}`);
    await route.continue();
  });
  await page.reload();
  await page.getByText("proofs check out").waitFor();
  assert.equal(await page.getByText("PROOF FAILED").count(), 0);
  await page.unroute("**/api/log/consistency*");

  // The page at a desk and on a phone, light and dark: nothing scrolls sideways.
  await page.reload();
  await page.locator(".wave path").waitFor({ state: "attached" });
  await page.getByLabel("start of stretch 1 in seconds").waitFor();
  await page.getByText("proofs check out").waitFor();
  await page.waitForFunction(() => document.querySelector("video")?.readyState >= 2);
  for (const [width, height] of [[1440, 1100], [390, 844]]) {
    for (const colorScheme of ["light", "dark"]) {
      await page.setViewportSize({ width, height });
      await page.emulateMedia({ colorScheme });
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${width} px scrolls sideways`);
      if (process.env.E2E_SCREENSHOTS) await page.screenshot({ path: join(process.env.E2E_SCREENSHOTS, `item-${width}-${colorScheme}.png`), fullPage: true });
    }
  }

  // Screens and number plates are looked for when they are asked for.
  await page.getByLabel("and screens").check();
  await page.getByLabel("and number plates").check();
  const detections = async () => (await (await api(olga, `/api/items/${item}/jobs`)).json()).filter((j) => j.kind === "detect" && j.status === "done").length;
  const asked = page.waitForRequest((r) => r.url().endsWith(`/api/items/${item}/detect?screens=true&plates=true`));
  await page.getByRole("button", { name: "Find faces" }).click();
  await asked;
  await until("the second detect job", async () => (await detections()) === 2);

  // Taking the sound out is in the log like every other action.
  const { history } = await (await api(olga, `/api/items/${item}`)).json();
  const kinds = history.map((h) => h.entry.event.type);
  assert.ok(kinds.includes("regions_saved") && kinds.includes("viewed"), kinds.join(" "));
  assert.deepEqual(errors, []);
  await context.close();
});
