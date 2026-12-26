// The page: what happened in plain words, tied line by line to the Merkle tree that was signed.
// All the checking is verify.js; this file only draws and alters.
import { decodeEntry, hex, leafHash, nodeHash, verify } from "./verify.js";

const $ = (id) => document.getElementById(id);
const make = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter((c) => c !== null && c !== undefined && c !== false));
  return node;
};
const svg = (tag, attributes) => {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attributes)) node.setAttribute(k, v);
  return node;
};
const load = async (path) => {
  const response = await fetch(path);
  if (!response.ok) throw new Error(`${path}: ${response.status}`);
  return response;
};
const b64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

async function sample(folder) {
  const bundle = await (await load(`${folder}/bundle.json`)).json();
  const files = new Map();
  for (const { item, path } of bundle.items ?? []) {
    if (path) files.set(item, new Uint8Array(await (await load(`${folder}/${path}`)).arrayBuffer()));
  }
  return { bundle, files };
}

// ---- the tree of the signed checkpoint, cut down to what the bundle shows ----

const split = (n) => {
  let k = 1;
  while (k * 2 < n) k *= 2;
  return k;
};
// The subtrees whose hashes prove leaf m, from the bottom up: RFC 6962 audit path.
const pathRanges = (m, n, start = 0) => {
  if (n === 1) return [];
  const k = split(n);
  return m < k
    ? [...pathRanges(m, k, start), [start + k, n - k]]
    : [...pathRanges(m - k, n - k, start + k), [start, k]];
};

async function treeOf(bundle) {
  const size = Number(bundle.checkpoint.split("\n")[1]);
  const known = new Set(bundle.entries.map((e) => e.index));
  const given = new Map();
  for (const line of bundle.entries) {
    pathRanges(line.index, size).forEach(([start, len], i) => line.proof?.[i] && given.set(`${start}+${len}`, b64(line.proof[i])));
  }
  const nodes = (start, len) => {
    if (![...known].some((i) => i >= start && i < start + len)) return { start, len, stub: given.get(`${start}+${len}`) };
    if (len === 1) return { start, len, leaf: true };
    const k = split(len);
    return { start, len, children: [nodes(start, k), nodes(start + k, len - k)] };
  };
  const tree = nodes(0, size);
  const lines = new Map(bundle.entries.map((e) => [e.index, e.data]));
  await hashTree(tree, lines, "was");
  return tree;
}

// A missing line leaves no hash for anything above it.
async function hashTree(node, lines, key) {
  if (node.stub !== undefined) node[key] = node.stub;
  else if (node.leaf) node[key] = lines.has(node.start) ? await leafHash(new TextEncoder().encode(lines.get(node.start))) : null;
  else {
    const [a, b] = [await hashTree(node.children[0], lines, key), await hashTree(node.children[1], lines, key)];
    node[key] = a && b ? await nodeHash(a, b) : null;
  }
  return node[key];
}

const changed = (node) => !node.now || !node.was || hex(node.now) !== hex(node.was);

// ---- the story of each line ----

const original = await sample("sample");
const fullLog = await sample("sample-log");
const key = (await (await load("sample/log.pub")).text()).trim();
const earlier = await (await load("sample/earlier.checkpoint")).text();
// A second service with its own key: it signs a checkpoint only if the log grew from the last one.
const witness = (await (await load("sample/witness.pub")).text()).trim();
// The export as the log's own keeper could forge it: same files, one line gone, signed again.
const rebuilt = { bundle: await (await load("sample-rebuilt/bundle.json")).json(), files: original.files };

// What each item is, in words, from the unaltered log.
const things = new Map();
for (const { data } of fullLog.bundle.entries) {
  const entry = decodeEntry(data);
  if (entry?.event.type === "received") things.set(entry.item, "the recording");
  if (entry?.event.type === "derived") things.set(entry.item, "the redacted copy");
}
const name = (who) => (who === "service" ? "The service" : who.charAt(0).toUpperCase() + who.slice(1));
const thing = (item) => things.get(item) ?? "a file";
const viewed = (what, item) =>
  ({
    preview: `watched ${thing(item)}`,
    thumbnail: `saw the thumbnail of ${thing(item)}`,
    history: `read the history of ${thing(item)}`,
    case: "opened the case page",
    areas: "looked at the areas to hide",
    transcript: "read what is said",
    log: "read the whole log",
    "export bundle": `downloaded ${thing(item)} in the export`,
  })[what] ?? `read ${what.startsWith("content") ? thing(item) : what}`;

const day = (time) => new Date(time).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric", timeZone: "UTC" }).replaceAll(" ", "\u00a0");

function story(e) {
  if (!e) return "An unreadable line";
  const who = name(e.actor);
  const event = e.event;
  switch (event.type) {
    case "case_opened": return `${who} opened case ${e.case}, “${event.title}”`;
    case "access_granted": return `${who} let ${name(event.user)} into the case as ${event.role}`;
    case "access_revoked": return `${who} took ${name(event.user)} off the case`;
    case "received": return `${who} handed in ${event.file.name}; its fingerprint was written down`;
    case "preview_made": return `The service made a viewing copy of ${thing(e.item)}`;
    case "viewed": return `${who} ${viewed(event.what, e.item)}`;
    case "denied": return `${who} was refused: ${event.what}`;
    case "regions_saved": return `${who} approved what to hide`;
    case "derived": return "The service made a copy with that hidden, tied to the recording";
    case "exported": return `${who} exported ${thing(e.item)} to ${event.recipient}`;
    case "retention_set": return `${thing(e.item).replace(/^./, (c) => c.toUpperCase())} must be kept ${event.until ? `until ${day(event.until)}` : "until someone decides"}`;
    case "hold_set": return `${who} put it on legal hold: ${event.reason}`;
    case "hold_released": return `${who} lifted the legal hold: ${event.reason}`;
    case "deleted": return `${who} deleted the content: ${event.reason}`;
    default: return event.type;
  }
}

// ---- state ----

let state, seen, pristine, tree, videos = [], active = null;

async function reset(from = original) {
  state = { bundle: structuredClone(from.bundle), files: new Map([...from.files].map(([k, v]) => [k, v.slice()])) };
  seen = null;
  pristine = from;
  tree = await treeOf(from.bundle);
}

const lineOf = (type) => state.bundle.entries.findIndex((e) => decodeEntry(e.data)?.event.type === type);

const attacks = [
  ["Edit one byte of the video", () => {
    const data = [...state.files.values()][0];
    data[data.length >> 1] ^= 1;
  }],
  ["Say someone else watched it", () => {
    const line = state.bundle.entries[lineOf("viewed")];
    line.data = line.data.replace(/"actor":"[^"]+"/, '"actor":"mallory"');
  }],
  ["Delete a line of history", () => state.bundle.entries.splice(lineOf("viewed"), 1)],
  ["Hide that it was exported", () => state.bundle.entries.pop()],
  ["Slip in another file", () => state.files.set("extra", new Uint8Array([1, 2, 3]))],
  ["Rebuild the log with its real key", () => reset(rebuilt)],
  ["Forge the signature", () => {
    // The first signature line is the log's; the witness signs below it.
    state.bundle.checkpoint = state.bundle.checkpoint.replace(/^(\u2014 \S+ .{20}).{8}/m, "$1AAAAAAAA");
  }],
  ["Cut the end of the whole log", async () => {
    await reset(fullLog);
    state.bundle.entries.pop();
  }],
  ["Check against a copy saved earlier", () => (seen = earlier), "calm"],
];

// ---- checking and drawing ----

const missing = () => {
  const here = new Set(state.bundle.entries.map((e) => e.index));
  return pristine.bundle.entries.map((e) => e.index).filter((i) => !here.has(i));
};

/** One sentence: the most telling of the failed checks, in words. */
function reason(failed, edited, gone) {
  const has = (check) => failed.some((f) => f.check === check);
  if (has("checkpoint.signature")) return "The signature on the root is wrong, so nobody vouches for this history.";
  if (has("content.unlisted")) return "There is a file here that no line of the history ever recorded.";
  if (gone.length) return `Line ${gone[0]} is gone: without its fingerprint the branch above it cannot be rebuilt, and the root does not come out.`;
  if (edited.length) return `Line ${edited[0]} was changed: its fingerprint changed, and so did every node from it up to the signed root.`;
  if (has("content.match")) return "The video is not the file that was handed in: its bytes no longer give the fingerprint written on that line.";
  if (has("seen.truncated")) return "Lines you saw earlier are no longer there.";
  if (has("checkpoint.witnessed")) return "Every line adds up and the signature is real: whoever holds the log's key rewrote the history and signed it again. Only the witness, a second service that saw the old history, has not signed this one.";
  return failed[0]?.detail ?? "";
}

let drawing = 0;
async function check() {
  const turn = ++drawing;
  const { findings } = await verify(state.bundle, state.files, { pinnedKey: key, seen, witnesses: [witness] });
  const failed = findings.filter((f) => f.status === "fail");
  const lines = new Map(state.bundle.entries.map((e) => [e.index, e.data]));
  await hashTree(tree, lines, "now");
  if (turn !== drawing) return;

  const gone = missing();
  const was = new Map(pristine.bundle.entries.map((e) => [e.index, e.data]));
  const edited = state.bundle.entries.filter((e) => was.get(e.index) !== e.data).map((e) => e.index);
  const forged = failed.some((f) => f.check === "checkpoint.signature");

  $("verdict").classList.toggle("broken", failed.length > 0);
  $("word").textContent = failed.length ? "Broken" : "Intact";
  $("why").textContent = failed.length
    ? reason(failed, edited, gone)
    : `Every line adds up to the signed root, and ${state.files.size ? "both videos match their fingerprints" : "no file is claimed that is not there"}.${seen ? " It also extends the copy saved earlier." : ""}`;

  const rootChanged = !tree.now || hex(tree.now) !== hex(tree.was);
  const unseen = failed.some((f) => f.check === "checkpoint.witnessed");
  $("seal").classList.toggle("broken", forged || rootChanged || unseen);
  $("seal-title").textContent = forged ? "The signature does not verify"
    : rootChanged ? "The lines no longer give the signed root"
      : unseen ? "Signed by the log, but not by the witness" : "Root signed by the log and by a witness";
  $("root").textContent = hex(b64(state.bundle.checkpoint.split("\n")[2]));
  const size = Number(state.bundle.checkpoint.split("\n")[1]);
  $("chain-note").textContent = pristine === fullLog
    ? `The auditor's copy of the whole log: ${size} lines.`
    : `The signed tree has ${size} lines. This export shows ${pristine.bundle.entries.length} of them and proves the rest by fingerprint alone.`;

  $("findings").replaceChildren(...[...findings].sort((a, b) => (a.status === "fail" ? -1 : 0) - (b.status === "fail" ? -1 : 0)).map((f) =>
    make("li", { className: f.status }, make("b", { textContent: f.status === "fail" ? "FAIL" : f.status === "pass" ? "ok" : "note" }), make("span", { textContent: f.check }), make("span", { textContent: f.detail }))));

  // Which files no longer match, and on which line the fingerprint was written.
  const wrongFiles = new Set(failed.filter((f) => f.check === "content.match").map((f) => f.detail.split(":")[0]));
  drawRows(new Set(edited), new Set(gone), wrongFiles, failed);
  for (const figure of $("exhibits").children) figure.classList.toggle("broken", wrongFiles.has(figure.dataset.item) || figure.dataset.item === "extra");
  drawTree();
}

const rowOf = new Map();

function drawRows(edited, gone, wrongFiles, failed) {
  const open = new Set([...$("rows").querySelectorAll("li.open")].map((li) => Number(li.dataset.index)));
  const current = new Map(state.bundle.entries.map((e) => [e.index, e]));
  const before = new Map(pristine.bundle.entries.map((e) => [e.index, e]));
  const gaps = new Set(failed.filter((f) => f.check === "history.chain").map((f) => Number(f.detail.split(" ").at(-1))));
  rowOf.clear();
  const rows = [];
  const visit = (node) => {
    if (node.children) return node.children.forEach(visit);
    if (!node.leaf) {
      const li = make("li", { className: "other", textContent: node.len === 1 ? `Line ${node.start}: another file's history, fingerprint only` : `Lines ${node.start} to ${node.start + node.len - 1}: not part of this export, fingerprint only` });
      rowOf.set(node, li);
      return rows.push(li);
    }
    const line = current.get(node.start) ?? before.get(node.start);
    const e = decodeEntry(line.data);
    let flag = "";
    if (gone.has(node.start)) flag = "This line was taken out.";
    else if (edited.has(node.start)) flag = "This line is not what was signed.";
    else if (e?.event.file && wrongFiles.has(e.item)) flag = "The video's bytes no longer give the fingerprint written here.";
    else if (gaps.has(node.start)) flag = "The line before this one is missing.";
    const said = make("span", { className: "said", textContent: story(e) });
    const li = make("li", { className: [flag && "broken", gone.has(node.start) && "missing"].filter(Boolean).join(" ") },
      make("div", { className: "row" },
        make("time", { textContent: e?.time.slice(11, 19) ?? "", title: e?.time ?? "" }),
        make("p", {}, said, flag && make("span", { className: "flag", textContent: flag })),
        !gone.has(node.start) && make("button", { type: "button", textContent: "view record", ariaExpanded: "false", onclick: () => toggle(li, node.start) })));
    li.dataset.index = node.start;
    rowOf.set(node, li);
    rows.push(li);
    if (open.has(node.start) && !gone.has(node.start)) toggle(li, node.start);
  };
  visit(tree);
  $("rows").replaceChildren(...rows);
}

function toggle(li, index) {
  const button = li.querySelector("button");
  const shown = li.querySelector("textarea");
  li.classList.toggle("open", !shown);
  button.ariaExpanded = String(!shown);
  button.textContent = shown ? "view record" : "hide record";
  if (shown) return shown.remove();
  const line = state.bundle.entries.find((e) => e.index === index);
  const field = make("textarea", { rows: 6, value: line.data, spellcheck: false, ariaLabel: `record of line ${index}: edit it and the check runs again` });
  field.addEventListener("change", () => {
    line.data = field.value;
    press(null);
    check();
  });
  li.append(field);
}

/** Leaves at the right, beside their lines; the root at the left. */
function drawTree() {
  const step = matchMedia("(max-width: 900px)").matches ? 11 : 22;
  const height = (node) => (node.children ? 1 + Math.max(...node.children.map(height)) : 0);
  const width = height(tree) * step + 16;
  const box = $("rows");
  const out = svg("g", {});
  const dots = svg("g", {});
  const place = (node) => {
    const bad = changed(node);
    const x = width - 8 - height(node) * step;
    let y;
    if (node.children) {
      const points = node.children.map(place);
      y = (points[0].y + points[1].y) / 2;
      for (const child of points) out.append(svg("path", { d: `M${child.x} ${child.y}H${x}V${y}`, class: child.bad ? "bad" : "" }));
      dots.append(svg("circle", { cx: x, cy: y, r: node === tree ? 6 : 3, class: bad ? "bad" : "" }));
      return { x, y, bad };
    }
    // Level with the first line of the sentence beside it.
    const li = rowOf.get(node);
    const text = (li.querySelector("p") ?? li).getBoundingClientRect();
    y = text.top - box.getBoundingClientRect().top + Math.min(text.height, li.matches(".other") ? text.height : 21) / 2;
    // A line or a stub reaches the right edge; inner levels stop at their own column.
    const end = width - 8;
    out.append(svg("path", { d: `M${end} ${y}H${x}`, class: bad ? "bad" : "" }));
    dots.append(node.leaf
      ? svg("circle", { cx: end, cy: y, r: 4.5, class: bad ? "bad" : "" })
      : svg("rect", { x: end - 4, y: y - 4, width: 8, height: 8, class: bad ? "bad" : "" }));
    return { x, y, bad };
  };
  place(tree);
  const drawn = $("tree");
  drawn.setAttribute("width", width);
  drawn.setAttribute("height", box.offsetHeight);
  drawn.replaceChildren(out, dots);
}

// The sound of a file as a curve, decoded by the browser from the same bytes that are checked: a
// stretch that was taken out shows at a glance.
let audio;
function loudness(data, video) {
  const box = make("div", { className: "wave", hidden: true });
  const head = make("i", {});
  audio ??= new OfflineAudioContext(1, 1, 44100);
  audio.decodeAudioData(data.slice().buffer).then((sound) => {
    const samples = sound.getChannelData(0);
    const each = Math.ceil(samples.length / 240);
    let d = "";
    for (let i = 0; i * each < samples.length; i++) {
      let loudest = 0;
      for (const s of samples.subarray(i * each, (i + 1) * each)) loudest = Math.max(loudest, Math.abs(s));
      const h = Math.max(0.6, Math.min(1, loudest * 1.4) * 48);
      d += `M${i + 0.5} ${50 - h}V${50 + h}`;
    }
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", "0 0 240 100");
    svg.setAttribute("preserveAspectRatio", "none");
    const path = document.createElementNS(svg.namespaceURI, "path");
    path.setAttribute("d", d);
    svg.append(path);
    box.replaceChildren(svg, head);
    box.hidden = false;
    video.addEventListener("timeupdate", () => (head.style.left = `${(100 * video.currentTime) / sound.duration}%`));
  // A file with no sound, or one altered past decoding, has no curve.
  }, () => {});
  box.setAttribute("aria-hidden", "true");
  return box;
}

function drawExhibits() {
  videos.forEach(URL.revokeObjectURL);
  videos = [];
  // The recording first, then what was made from it, then anything nobody recorded.
  const order = ["the recording", "the redacted copy"];
  const rank = ([id]) => (order.includes(thing(id)) ? order.indexOf(thing(id)) : order.length);
  const shown = [...state.files].sort((a, b) => rank(a) - rank(b)).map(([id, data], i) => {
    const video = make("video", { muted: true, loop: true, playsInline: true, preload: "auto" });
    video.setAttribute("aria-label", `${thing(id)}, zoomed to the faces; click to play or pause`);
    video.tabIndex = 0;
    videos.push(URL.createObjectURL(new Blob([data], { type: "video/mp4" })));
    video.src = videos.at(-1);
    if (!matchMedia("(prefers-reduced-motion: reduce)").matches) video.autoplay = true;
    // Both play from the same moment, so the same face can be compared side by side.
    const play = () => (video.paused ? video.play() : video.pause());
    video.addEventListener("click", play);
    video.addEventListener("keydown", (e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), play()));
    const label = id === "extra" ? "a file from nowhere" : ["recording", "redacted copy"][rank([id])];
    const hear = make("button", { type: "button", className: "hear", textContent: "Listen", ariaPressed: "false" });
    hear.addEventListener("click", () => {
      const listen = hear.ariaPressed !== "true";
      // One voice at a time, from the start, so the two copies can be compared by ear.
      for (const other of document.querySelectorAll("#exhibits video")) other.muted = true;
      for (const other of document.querySelectorAll(".hear")) other.ariaPressed = "false";
      if (!listen) return;
      hear.ariaPressed = "true";
      video.muted = false;
      video.currentTime = 0;
      video.play();
    });
    const wave = loudness(data, video);
    const figure = make("figure", {}, make("div", { className: "lens" }, video), wave,
      make("figcaption", {}, make("b", { textContent: `Exhibit ${"ABCDEF"[i]}` }), make("span", { textContent: label ?? "a file" }), hear));
    figure.dataset.item = id;
    return figure;
  });
  $("exhibits").replaceChildren(...(shown.length ? shown : [make("p", { className: "fine", textContent: "An auditor's copy of the log carries no videos." })]));
}

const press = (chosen) => {
  active = chosen;
  for (const b of $("attacks").children) if (b.dataset.name !== "undo") b.ariaPressed = String(b === chosen);
};

const buttons = attacks.map(([label, apply, kind]) => {
  const button = make("button", { type: "button", textContent: label, className: kind ?? "", ariaPressed: "false" });
  button.dataset.name = label;
  button.addEventListener("click", async () => {
    await reset();
    await apply();
    press(button);
    drawExhibits();
    await check();
    // On a narrow screen the chain is below the buttons: bring the break into view.
    if (matchMedia("(max-width: 900px)").matches && $("verdict").classList.contains("broken")) {
      const smooth = matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth";
      (document.querySelector("#rows li.broken") ?? $("seal")).scrollIntoView({ block: "center", behavior: smooth });
    }
  });
  return button;
});
const undo = make("button", { type: "button", textContent: "Undo everything" });
undo.dataset.name = "undo";
undo.addEventListener("click", async () => {
  await reset();
  press(null);
  drawExhibits();
  await check();
});
$("attacks").replaceChildren(...buttons, undo);

new ResizeObserver(() => rowOf.size && drawTree()).observe($("rows"));
await reset();
drawExhibits();
await check();
