// The web application in a real browser: an upload carries on after the page is reloaded, and an
// area to hide can be drawn, moved and resized by dragging on the picture.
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
  const footage = readFileSync(join(root, "demo/footage/park.mp4"));
  const b64 = (s) => Buffer.from(s).toString("base64");
  const tus = { "Tus-Resumable": "1.0.0" };
  const made = await api(olga, "/uploads", {
    method: "POST",
    headers: { ...tus, "Upload-Length": String(footage.length), "Upload-Metadata": `case ${b64("e2e")},filename ${b64("park.mp4")},filetype ${b64("video/mp4")}` },
  });
  const location = made.headers.get("location");
  await api(olga, location, { method: "PATCH", headers: { ...tus, "Upload-Offset": "0", "Content-Type": "application/offset+octet-stream" }, body: footage });
  const item = location.split("/").pop();
  for (let i = 0; ; i++) {
    const jobs = await (await api(olga, `/api/items/${item}/jobs`)).json();
    if (jobs.some((j) => j.kind === "preview" && j.status === "done")) break;
    assert.ok(i < 600 && !jobs.some((j) => j.status === "failed"), JSON.stringify(jobs));
    await new Promise((r) => setTimeout(r, 200));
  }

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
