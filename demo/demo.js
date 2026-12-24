import { decodeEntry, verify } from "./verify.js";

const $ = (id) => document.getElementById(id);
const load = async (path) => {
  const response = await fetch(path);
  if (!response.ok) throw new Error(`${path}: ${response.status}`);
  return response;
};

async function sample(folder) {
  const bundle = await (await load(`${folder}/bundle.json`)).json();
  const files = new Map();
  for (const { item, path } of bundle.items ?? []) {
    if (path) files.set(item, new Uint8Array(await (await load(`${folder}/${path}`)).arrayBuffer()));
  }
  return { bundle, files };
}

const original = await sample("sample");
const fullLog = await sample("sample-log");
const key = (await (await load("sample/log.pub")).text()).trim();
const earlier = await (await load("sample/earlier.checkpoint")).text();

let state;
let seen = null;
let videos = [];

function reset(from = original) {
  state = { bundle: structuredClone(from.bundle), files: new Map([...from.files].map(([k, v]) => [k, v.slice()])) };
  seen = null;
}

const lineOf = (type) => state.bundle.entries.findIndex((e) => decodeEntry(e.data)?.event.type === type);

const attacks = [
  ["Put it back", () => reset(), "The bundle as the service exported it."],
  ["Flip one byte of the video", () => {
    const data = [...state.files.values()][0];
    data[data.length >> 1] ^= 1;
  }, "One bit in the middle of the first file was flipped."],
  ["Rewrite who viewed it", () => {
    const line = state.bundle.entries[lineOf("viewed")];
    line.data = line.data.replace(/"actor":"[^"]+"/, '"actor":"someone-else"');
  }, "The name in one entry was changed."],
  ["Remove an entry", () => state.bundle.entries.splice(lineOf("viewed"), 1), "One line of the history is gone."],
  ["Hide the export", () => state.bundle.entries.pop(), "The last entry was dropped."],
  ["Slip in another file", () => state.files.set("extra", new Uint8Array([1, 2, 3])), "A file that no entry accounts for was added."],
  ["Swap the signature", () => {
    state.bundle.checkpoint = state.bundle.checkpoint.replace(/.{8}=*\n$/, "AAAAAA==\n");
  }, "The signature of the checkpoint was altered."],
  ["Compare with a checkpoint you kept", () => (seen = earlier), "An untouched bundle, checked against a checkpoint saved earlier: the log must extend it."],
  ["Cut the end of the whole log", () => {
    reset(fullLog);
    state.bundle.entries.pop();
  }, "The auditor's copy of the whole log, with its last entry removed."],
];

async function check() {
  const { findings, ok } = await verify(state.bundle, state.files, { pinnedKey: key, seen });
  $("verdict").textContent = ok ? "VERIFIED" : "NOT VERIFIED";
  $("verdict").className = `verdict ${ok ? "ok" : "bad"}`;
  findings.sort((a, b) => (a.status === "fail" ? 0 : 1) - (b.status === "fail" ? 0 : 1));
  $("findings").replaceChildren(...findings.map((f) => {
    const row = document.createElement("li");
    row.className = `finding ${f.status}`;
    for (const [tag, text] of [["b", f.status === "fail" ? "FAIL" : f.status === "pass" ? "ok" : "note"], ["span", f.check], ["span", f.detail]]) {
      const cell = document.createElement(tag);
      cell.textContent = text;
      row.append(cell);
    }
    return row;
  }));
}

function draw() {
  videos.forEach(URL.revokeObjectURL);
  videos = [];
  $("videos").replaceChildren(...[...state.files].filter(([id]) => id !== "extra").map(([id, data]) => {
    const figure = document.createElement("figure");
    const video = document.createElement("video");
    video.controls = video.muted = video.playsInline = true;
    video.preload = "metadata";
    videos.push(URL.createObjectURL(new Blob([data], { type: "video/mp4" })));
    video.src = videos.at(-1);
    const derived = state.bundle.entries.some((e) => {
      const entry = decodeEntry(e.data);
      return entry?.item === id && entry.event.type === "derived";
    });
    const caption = document.createElement("figcaption");
    caption.textContent = `${derived ? "Copy rendered from the detector's areas" : "Original"} · ${id}`;
    figure.append(video, caption);
    return figure;
  }));
  $("entries").replaceChildren(...state.bundle.entries.map((line) => {
    const row = document.createElement("li");
    row.value = line.index;
    const field = document.createElement("textarea");
    field.rows = 3;
    field.value = line.data;
    field.spellcheck = false;
    field.setAttribute("aria-label", `entry ${line.index}`);
    field.addEventListener("change", () => {
      line.data = field.value;
      field.classList.add("changed");
      $("done").textContent = `Entry ${line.index} was edited by you.`;
      check();
    });
    row.append(field);
    return row;
  }));
}

$("attacks").replaceChildren(...attacks.map(([name, apply, told]) => {
  const button = document.createElement("button");
  button.textContent = name;
  button.addEventListener("click", () => {
    reset();
    apply();
    $("done").textContent = told;
    draw();
    check();
  });
  return button;
}));

reset();
draw();
check();
