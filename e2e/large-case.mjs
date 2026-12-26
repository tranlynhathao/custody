// What opening a case of many items costs in the browser, for bench/load.
// Usage: DATABASE_URL=... node large-case.mjs path/to/custody-server DATA_DIR STORE_DIR
import { execFileSync, spawn } from "node:child_process";
import { chromium } from "playwright";

const [server, data, store] = process.argv.slice(2);
const base = "http://127.0.0.1:8232";
const token = execFileSync(server, ["dev-token", "--data", data, "--user", "olga"]).toString().trim();
const service = spawn(server, ["serve", "--listen", "127.0.0.1:8232", "--database-url", process.env.DATABASE_URL,
  "--data", data, "--store", store], { stdio: "ignore" });
while (!(await fetch(`${base}/health`).then((r) => r.ok, () => false))) await new Promise((r) => setTimeout(r, 200));

/** Lines in the log, as the newest checkpoint says. */
const lines = async () => Number((await (await fetch(`${base}/api/log/checkpoint`, { headers: { Authorization: `Bearer ${token}` } })).text()).split("\n")[1]);

const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
await page.addInitScript((t) => (sessionStorage.token = t), token);
let thumbnails = 0;
page.on("request", (r) => r.url().endsWith("/thumbnail") && thumbnails++);
const before = await lines();
const started = Date.now();
await page.goto(`${base}/#/case/big`, { timeout: 600_000 });
await page.locator(".item").first().waitFor({ timeout: 600_000 });
const shown = (Date.now() - started) / 1000;
// Until the log has stopped growing: every thumbnail fetched is a line in it.
let [last, quiet] = [await lines(), 0];
let settled = shown;
while (quiet < 5) {
  await page.waitForTimeout(2000);
  const now = await lines();
  quiet = now === last ? quiet + 1 : 0;
  if (now !== last) settled = (Date.now() - started) / 1000;
  last = now;
}
const listed = await page.locator(".item").count();
console.log("| opening the case page in a browser | measured |\n|---|---|");
console.log(`| items on the page | ${listed} |`);
console.log(`| first items shown after | ${shown.toFixed(1)} s |`);
console.log(`| the log stops growing after | ${settled.toFixed(1)} s |`);
console.log(`| thumbnails asked for | ${thumbnails} |`);
console.log(`| lines the visit added to the log | ${(await lines()) - before} |`);
await browser.close();
service.kill();
