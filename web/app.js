// The whole client: no framework, no build step. Proofs are checked here, in the browser,
// with the same code as the demo.
import { decodeEntry, leafHash, openCheckpoint, parseKey, toB64, verifyConsistency, verifyInclusion, hex } from "/verify.js";

const view = document.getElementById("view");
const who = document.getElementById("who");
let me = null;
let cleanup = [];

// ---- small helpers ----

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else if (k in node && typeof v !== "string") node[k] = v;
    else node.setAttribute(k, v);
  }
  node.append(...children.flat().filter((c) => c !== null && c !== undefined && c !== false));
  return node;
}
const card = (title, ...body) => el("section", { class: "card" }, title && el("h2", {}, title), ...body);
const tag = (text, kind = "info") => el("span", { class: `tag ${kind}` }, text);
const bytes = (n) => (n < 1e6 ? `${(n / 1e3).toFixed(0)} kB` : n < 1e9 ? `${(n / 1e6).toFixed(1)} MB` : `${(n / 1e9).toFixed(2)} GB`);
const when = (t) => (t ? t.replace("T", " ").replace("Z", " UTC") : "kept until someone decides");

let toastTimer;
function toast(message) {
  const t = document.getElementById("toast");
  t.textContent = message;
  t.className = "show";
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.className = ""), 4500);
}

async function api(path, options = {}) {
  const headers = { Authorization: `Bearer ${sessionStorage.token}`, ...options.headers };
  if (options.json !== undefined) {
    headers["Content-Type"] = "application/json";
    options.body = JSON.stringify(options.json);
  }
  const response = await fetch(path, { ...options, headers });
  if (response.status === 401) signOut();
  if (!response.ok) {
    const body = await response.json().catch(() => ({}));
    throw new Error(body.error ?? `${response.status} ${response.statusText}`);
  }
  return response;
}
const get = async (path) => (await api(path)).json();

// Wraps a handler so that a refusal is shown instead of lost.
const act = (work) => async (event) => {
  event?.preventDefault();
  try {
    await work(event);
  } catch (e) {
    toast(e.message);
  }
};

async function blobURL(path) {
  const url = URL.createObjectURL(await (await api(path)).blob());
  cleanup.push(() => URL.revokeObjectURL(url));
  return url;
}

function signOut() {
  sessionStorage.clear();
  me = null;
  location.hash = "#/";
  route();
}

// ---- pages ----

function signIn() {
  const input = el("textarea", { rows: 4, required: true, "aria-label": "Access token", class: "mono" });
  input.style.width = "100%";
  view.replaceChildren(card("Sign in",
    el("p", { class: "muted" }, "Paste an access token from your identity provider. With the local test issuer: ",
      el("code", {}, "custody-server dev-token --user sam --role supervisor")),
    el("form", { onsubmit: act(async () => {
      sessionStorage.token = input.value.trim();
      try {
        me = await get("/api/me");
      } catch (e) {
        sessionStorage.clear();
        throw e;
      }
      route();
    }) }, input, el("button", { class: "primary" }, "Sign in"))));
}

async function casesPage() {
  const cases = await get("/api/cases");
  const id = el("input", { placeholder: "case id", required: true, pattern: "[A-Za-z0-9_-]{1,64}" });
  const title = el("input", { placeholder: "title", required: true, maxlength: 200 });
  const kind = el("select", { "aria-label": "kind of case" }, ["traffic", "incident", "felony", "homicide"].map((k) => el("option", {}, k)));
  view.replaceChildren(
    el("h1", {}, "Cases"),
    card(null, cases.length
      ? el("table", {}, el("tr", {}, el("th", {}, "Case"), el("th", {}, "Kind"), el("th", {}, "Your role")),
          cases.map((c) => el("tr", {}, el("td", {}, el("a", { href: `#/case/${c.id}` }, c.id)), el("td", {}, c.kind), el("td", {}, c.role ?? "—"))))
      : el("p", { class: "muted" }, "No case is open to you.")),
    me.roles.includes("supervisor") && card("Open a case", el("form", { onsubmit: act(async () => {
      await api("/api/cases", { method: "POST", json: { id: id.value, title: title.value, kind: kind.value } });
      location.hash = `#/case/${id.value}`;
    }) }, id, title, kind, el("button", { class: "primary" }, "Open"))));
}

// ---- resumable upload (tus 1.0) ----

const PIECE = 4 << 20;
const pendingKey = (caseId, file) => `upload:${caseId}:${file.name}:${file.size}:${file.lastModified}`;

async function upload(caseId, file, report) {
  const key = pendingKey(caseId, file);
  const tus = { "Tus-Resumable": "1.0.0" };
  const b64 = (s) => toB64(new TextEncoder().encode(s));
  let url = JSON.parse(localStorage[key] ?? "null")?.url;
  let offset = 0;
  if (url) {
    try {
      offset = Number((await api(url, { method: "HEAD", headers: tus })).headers.get("upload-offset"));
    } catch {
      url = null;
    }
  }
  if (!url) {
    const meta = `case ${b64(caseId)},filename ${b64(file.name)},filetype ${b64(file.type || "application/octet-stream")}`;
    const made = await api("/uploads", { method: "POST", headers: { ...tus, "Upload-Length": file.size, "Upload-Metadata": meta } });
    url = made.headers.get("location");
  }
  while (offset < file.size) {
    localStorage[key] = JSON.stringify({ url, name: file.name, size: file.size, offset });
    report(offset / file.size);
    const response = await api(url, {
      method: "PATCH",
      headers: { ...tus, "Upload-Offset": offset, "Content-Type": "application/offset+octet-stream" },
      body: file.slice(offset, offset + PIECE),
    });
    offset = Number(response.headers.get("upload-offset"));
  }
  localStorage.removeItem(key);
  report(1);
}

function uploader(caseId) {
  const bar = el("progress", { max: 1, value: 0, hidden: true, "aria-label": "upload progress" });
  const input = el("input", { type: "file", "aria-label": "file to upload" });
  const unfinished = Object.keys(localStorage).filter((k) => k.startsWith(`upload:${caseId}:`)).map((k) => JSON.parse(localStorage[k]));
  return card("Add evidence",
    unfinished.map((u) => el("p", {}, tag("unfinished", "warn"), `${u.name}: ${Math.floor((100 * u.offset) / u.size)} % had arrived. Choose the same file again to continue.`)),
    el("form", { onsubmit: act(async () => {
      const file = input.files[0];
      if (!file) throw new Error("Choose a file first");
      bar.hidden = false;
      await upload(caseId, file, (f) => (bar.value = f));
      toast(`${file.name} received and recorded`);
      route();
    }) }, input, el("button", { class: "primary" }, "Upload")),
    bar);
}

// ---- case ----

const PER_PAGE = 100;

async function casePage(id) {
  const c = await get(`/api/cases/${id}`);
  const lead = c.role === "lead";
  const writer = lead || c.role === "contributor";
  const records = me.roles.includes("records");
  const chosen = new Set();
  const recipient = el("input", { placeholder: "recipient, e.g. district court", required: true });
  // A thumbnail is fetched, and so recorded as seen, only once it is on the screen.
  const pictures = new Map();
  const onScreen = new IntersectionObserver((entries) => {
    for (const { isIntersecting, target } of entries) {
      if (!isIntersecting) continue;
      onScreen.unobserve(target);
      blobURL(`/api/items/${pictures.get(target)}/thumbnail`).then((src) => target.replaceChildren(el("img", { src, alt: "" })), () => {});
    }
  });
  cleanup.push(() => onScreen.disconnect());
  const itemCard = (item) => {
    const picture = el("div", { class: "thumb" }, item.deleted_at ? "deleted" : item.media_type.split("/")[0]);
    if (c.role && !item.deleted_at && item.media_type.startsWith("video/")) {
      pictures.set(picture, item.id);
      onScreen.observe(picture);
    }
    return el("div", { class: "item" }, picture,
      el("a", { href: `#/item/${item.id}` }, item.name),
      el("span", { class: "muted" }, `${bytes(item.size)} · ${when(item.created_at)}`),
      el("div", {},
        item.source_item && tag("hidden copy"),
        (item.hold_reason || c.hold_reason) && tag("legal hold", "warn"),
        item.deleted_at && tag("deleted", "bad")),
      lead && el("label", {}, el("input", { type: "checkbox", onchange: (e) => (e.target.checked ? chosen.add(item.id) : chosen.delete(item.id)) }), " export"));
  };
  // A case of thousands of items is shown a page at a time.
  const items = el("div", { class: "grid" });
  const more = el("button", { onclick: () => showMore() });
  const showMore = () => {
    items.append(...c.items.slice(items.childElementCount, items.childElementCount + PER_PAGE).map(itemCard));
    const left = c.items.length - items.childElementCount;
    more.hidden = !left;
    more.textContent = `Show ${Math.min(PER_PAGE, left)} more of ${left}`;
  };
  showMore();

  const holdReason = el("input", { placeholder: "reason", required: true });
  const user = el("input", { placeholder: "user", required: true });
  const role = el("select", { "aria-label": "role" }, ["viewer", "contributor", "lead"].map((r) => el("option", {}, r)));
  view.replaceChildren(
    el("h1", {}, c.title, " ", el("span", { class: "muted" }, c.id)),
    el("p", {}, tag(c.kind), c.hold_reason && tag(`legal hold: ${c.hold_reason}`, "warn"), el("span", { class: "muted" }, "Opening this page was recorded in the log.")),
    writer && uploader(id),
    card("Evidence", c.items.length ? [items, more] : el("p", { class: "muted" }, "Nothing has been added yet.")),
    lead && card("Export a bundle",
      el("p", { class: "muted" }, "The bundle holds the chosen files, their history and the proofs. ", el("code", {}, "custody verify"), " checks it offline."),
      el("form", { onsubmit: act(async () => {
        if (!chosen.size) throw new Error("Choose items with their export box");
        const made = await (await api(`/api/cases/${id}/exports`, { method: "POST", json: { items: [...chosen], recipient: recipient.value } })).json();
        const link = el("a", { href: await blobURL(`/api/exports/${made.export_id}/bundle.tar`), download: `custody-${made.export_id}.tar` });
        link.click();
        toast("Bundle exported and recorded");
      }) }, recipient, el("button", { class: "primary" }, "Export"))),
    (lead || records) && card("Legal hold on the whole case",
      el("form", { onsubmit: act(async () => {
        await api(`/api/cases/${id}/hold`, { method: c.hold_reason ? "DELETE" : "PUT", json: { reason: holdReason.value } });
        route();
      }) }, holdReason, el("button", {}, c.hold_reason ? "Release hold" : "Set hold"))),
    card("Who has access",
      el("table", {}, c.members.map((m) => el("tr", {}, el("td", {}, m.user), el("td", {}, m.role),
        el("td", {}, lead && m.user !== me.user && el("button", { class: "danger", onclick: act(async () => {
          await api(`/api/cases/${id}/members/${encodeURIComponent(m.user)}`, { method: "DELETE" });
          route();
        }) }, "Remove"))))),
      lead && el("form", { onsubmit: act(async () => {
        await api(`/api/cases/${id}/members/${encodeURIComponent(user.value)}`, { method: "PUT", json: { role: role.value } });
        route();
      }) }, user, role, el("button", {}, "Give access"))));
}

// ---- the areas to hide ----

const PAD = 0.25;
const MARGIN = 0.15;

function boxAt(track, t) {
  const keys = track.keys;
  if (t < keys[0].t - PAD || t > keys[keys.length - 1].t + PAD) return null;
  const next = keys.findIndex((k) => k.t > t);
  if (next === 0) return keys[0];
  if (next < 0) return keys[keys.length - 1];
  const a = keys[next - 1], b = keys[next], f = (t - a.t) / (b.t - a.t);
  const mix = (p, q) => p + (q - p) * f;
  return { x: mix(a.x, b.x), y: mix(a.y, b.y), w: mix(a.w, b.w), h: mix(a.h, b.h) };
}

const clamp = (v, lo = 0, hi = 1) => Math.min(hi, Math.max(lo, v));

function setKey(track, t, rect) {
  const key = { t: Math.round(t * 1000) / 1000, ...rect };
  track.keys = track.keys.filter((k) => Math.abs(k.t - key.t) > 0.05);
  track.keys.push(key);
  track.keys.sort((a, b) => a.t - b.t);
}

function editor(itemId, video, state, canEdit) {
  let regions = structuredClone(state.reviewed ?? state.found ?? { tracks: [] });
  regions.sound ??= [];
  let selected = null;
  let dirty = !state.reviewed && !!state.found;
  const layer = el("div", { class: "layer" });
  const lanes = el("div", { class: "lanes" });
  const seek = el("input", { type: "range", class: "seek", min: 0, step: 0.05, value: 0, "aria-label": "position in the video" });
  const save = el("button", { class: "primary", onclick: act(async () => {
    await api(`/api/items/${itemId}/regions`, { method: "PUT", json: regions });
    dirty = false;
    reviewed = true;
    toast("Reviewed areas saved and recorded");
    buttons();
  }) }, "Save reviewed areas");
  const render = el("button", { onclick: act(async () => {
    await api(`/api/items/${itemId}/redactions`, { method: "POST" });
    toast("Rendering the hidden copy");
    watch(itemId);
  }) }, "Make hidden copy");
  // Faces are always looked for; screens and number plates when they are asked for.
  const wanted = { screens: false, plates: false };
  const want = (key, label) => el("label", { class: "want" },
    el("input", { type: "checkbox", onchange: (e) => { wanted[key] = e.target.checked; } }), label);
  const find = el("button", { onclick: act(async () => {
    await api(`/api/items/${itemId}/detect?screens=${wanted.screens}&plates=${wanted.plates}`, { method: "POST" });
    toast("Looking for what to hide");
    watch(itemId);
  }) }, "Find faces");
  const kinds = el("div", { class: "row kinds" });
  const kindOf = (track) => track.kind ?? "face";
  const nameOf = (track) => `${track.person ? "head" : { face: "area", screen: "screen", plate: "plate" }[kindOf(track)]} ${track.id}`;
  let reviewed = !!state.reviewed;
  const buttons = () => {
    save.disabled = !dirty;
    render.disabled = dirty || !reviewed;
  };

  const changed = () => {
    dirty = true;
    buttons();
    paint();
    timeline();
    stretches();
  };

  // One switch for all the areas of a kind, when a copy should show them.
  function switches() {
    const present = ["face", "screen", "plate"].filter((kind) => regions.tracks.some((t) => kindOf(t) === kind));
    if (present.length < 2) return kinds.replaceChildren();
    kinds.replaceChildren(...present.map((kind) => {
      const of = regions.tracks.filter((t) => kindOf(t) === kind);
      const on = of.some((t) => t.on);
      const name = { face: "faces and heads", screen: "screens", plate: "number plates" }[kind];
      return el("button", { "aria-pressed": String(on), onclick: () => { of.forEach((t) => { t.on = !on; }); changed(); } }, `${name}: ${on ? "hidden" : "shown"}`);
    }));
  }

  // The sound: a loudness curve on which a drag picks a stretch to take out.
  const wave = el("div", { class: "wave", hidden: true });
  const head = el("div", { class: "head" });
  const soundList = el("div", { class: "stretches" });
  let seconds = 0;

  get(`/api/items/${itemId}/waveform`).then((sound) => {
    seconds = sound.seconds;
    if (!sound.peaks.length) {
      soundList.replaceChildren(el("p", { class: "muted" }, "This video has no sound."));
      return;
    }
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", `0 0 ${sound.peaks.length} 100`);
    svg.setAttribute("preserveAspectRatio", "none");
    svg.setAttribute("aria-hidden", "true");
    const path = document.createElementNS(svg.namespaceURI, "path");
    path.setAttribute("d", sound.peaks.map((p, i) => `M${i + 0.5} ${50 - Math.max(0.6, p * 50)}V${50 + Math.max(0.6, p * 50)}`).join(""));
    svg.append(path);
    wave.replaceChildren(svg, head);
    wave.hidden = false;
    stretches();
  }).catch((e) => soundList.replaceChildren(el("p", { class: "muted" }, `The sound could not be read: ${e.message}`)));

  // What was said: a press on a word takes its stretch out, or puts it back.
  const speech = el("div", { class: "speech" });
  let said = null;
  const WHY = { phone: "phone number", number: "long number", date_of_birth: "date of birth", date: "date", address: "address", name: "name" };
  const cut = (word) => regions.sound.some((s) => s.from <= (word.from + word.to) / 2 && s.to > (word.from + word.to) / 2);
  // One stretch over these words, with the margin the model's times need, joined to what it touches.
  function takeOut(first, last) {
    const [before, after] = said.pad;
    let from = Math.max(0, said.words[first].from - before);
    let to = said.words[last].to + after;
    if (seconds) to = Math.min(seconds, to);
    const apart = regions.sound.filter((s) => s.to < from || s.from > to);
    const joined = regions.sound.filter((s) => !(s.to < from || s.from > to));
    from = Math.min(from, ...joined.map((s) => s.from));
    to = Math.max(to, ...joined.map((s) => s.to));
    regions.sound = apart;
    addStretch(from, to);
  }
  function putBack(word) {
    const middle = (word.from + word.to) / 2;
    regions.sound = regions.sound.filter((s) => !(s.from <= middle && s.to > middle));
    changed();
  }
  function transcript() {
    if (!said?.words) return;
    const why = new Map();
    for (const s of said.suggestions) for (let i = s.first; i <= s.last; i++) why.set(i, WHY[s.why]);
    const words = said.words.map((word, i) => el("button", {
      class: `word${why.has(i) ? " suggested" : ""}${cut(word) ? " out" : ""}`,
      title: `${why.has(i) ? `suggested: ${why.get(i)}, ` : ""}${word.from.toFixed(1)} s`,
      "aria-pressed": String(cut(word)),
      onclick: () => {
        video.currentTime = word.from;
        if (canEdit) (cut(word) ? putBack(word) : takeOut(i, i));
      },
    }, word.text));
    const open = said.suggestions.filter((s) => !said.words.slice(s.first, s.last + 1).every(cut));
    speech.replaceChildren(
      el("h3", {}, "What is said"),
      said.words.length ? el("p", { class: "words" }, ...words.flatMap((w) => [w, " "])) : el("p", { class: "muted" }, "No words were heard."),
      canEdit && open.length > 0 && el("button", { onclick: () => open.forEach((s) => takeOut(s.first, s.last)) }, `Take out all ${open.length} suggested`),
      el("p", { class: "muted" }, "Underlined words look like a number, a date, an address or a name. The model mishears and the suggestions miss things: listen to the whole video before saving."));
  }
  async function listen() {
    said = await get(`/api/items/${itemId}/transcript`);
    const running = said.jobs.some((j) => j.kind === "transcribe" && (j.status === "queued" || j.status === "running"));
    const failed = said.jobs.filter((j) => j.kind === "transcribe").at(-1);
    if (said.words) return transcript();
    if (running) {
      speech.replaceChildren(el("p", { class: "muted" }, "Writing out what is said…"));
      const timer = setTimeout(act(listen), 1500);
      cleanup.push(() => clearTimeout(timer));
    } else if (said.available && canEdit) {
      speech.replaceChildren(
        failed?.status === "failed" ? el("p", { class: "muted" }, `It could not be written out: ${failed.error}`) : "",
        el("button", { onclick: act(async () => {
          await api(`/api/items/${itemId}/transcript`, { method: "POST" });
          await listen();
        }) }, "Write out what is said"));
    }
  }
  act(listen)();

  const at = (e) => {
    const box = wave.getBoundingClientRect();
    return clamp((e.clientX - box.left) / box.width) * seconds;
  };
  const round = (t) => Math.round(t * 100) / 100;
  const addStretch = (from, to) => {
    regions.sound.push({ from: round(from), to: round(to), beep: false });
    regions.sound.sort((a, b) => a.from - b.from);
    changed();
  };

  wave.addEventListener("pointerdown", (e) => {
    const start = at(e);
    const picked = el("div", { class: "cut picking" });
    wave.append(picked);
    wave.setPointerCapture(e.pointerId);
    const move = (ev) => {
      const t = at(ev);
      place(picked, Math.min(start, t), Math.max(start, t));
    };
    const up = (ev) => {
      wave.removeEventListener("pointermove", move);
      picked.remove();
      const t = at(ev);
      if (canEdit && Math.abs(t - start) > Math.max(0.05, seconds / 400)) addStretch(Math.min(start, t), Math.max(start, t));
      else video.currentTime = t;
    };
    wave.addEventListener("pointermove", move);
    wave.addEventListener("pointerup", up, { once: true });
  });

  function place(node, from, to) {
    Object.assign(node.style, { left: `${(100 * from) / seconds}%`, width: `${(100 * (to - from)) / seconds}%` });
  }

  function stretches() {
    transcript();
    if (!seconds || wave.hidden) return;
    wave.querySelectorAll(".cut").forEach((n) => n.remove());
    for (const span of regions.sound) {
      const node = el("div", { class: `cut${span.beep ? " beep" : ""}` });
      place(node, span.from, span.to);
      wave.append(node);
    }
    const number = (span, key, label) => el("input", { type: "number", min: 0, max: Math.ceil(seconds * 100) / 100, step: 0.01, value: span[key], "aria-label": label, disabled: !canEdit, onchange: (e) => {
      const value = clamp(Number(e.target.value), 0, seconds);
      const next = { ...span, [key]: round(value) };
      if (next.from < next.to) span[key] = next[key];
      changed();
    } });
    soundList.replaceChildren(...regions.sound.map((span, i) => el("div", { class: "row stretch" },
      el("span", {}, `sound ${i + 1}`), number(span, "from", `start of stretch ${i + 1} in seconds`), "to", number(span, "to", `end of stretch ${i + 1} in seconds`), "s",
      canEdit && el("button", { "aria-pressed": String(!!span.beep), onclick: () => { span.beep = !span.beep; changed(); } }, span.beep ? "beep" : "silence"),
      canEdit && el("button", { class: "danger", "aria-label": `keep stretch ${i + 1}`, onclick: () => { regions.sound.splice(i, 1); changed(); } }, "✕"))));
  }

  function paint() {
    const t = video.currentTime;
    // While checking, what will be taken out is not played.
    video.muted = regions.sound.some((s) => t >= s.from && t < s.to);
    if (seconds) head.style.left = `${(100 * t) / seconds}%`;
    layer.replaceChildren(...regions.tracks.map((track) => {
      const rect = boxAt(track, t);
      if (!rect) return null;
      const node = el("div", { class: `box ${kindOf(track)}${track.on ? "" : " off"}${track.id === selected ? " selected" : ""}`, "data-id": track.id, title: nameOf(track) }, canEdit && el("i"));
      // Shown as it will be hidden, with the margin.
      Object.assign(node.style, {
        left: `${100 * clamp(rect.x - rect.w * MARGIN)}%`, top: `${100 * clamp(rect.y - rect.h * MARGIN)}%`,
        width: `${100 * rect.w * (1 + 2 * MARGIN)}%`, height: `${100 * rect.h * (1 + 2 * MARGIN)}%`,
      });
      return node;
    }).filter(Boolean));
  }

  function timeline() {
    if (canEdit) switches();
    const d = video.duration || 1;
    lanes.replaceChildren(...regions.tracks.map((track) => {
      const span = el("div", { class: "span" });
      const first = track.keys[0].t, last = track.keys[track.keys.length - 1].t;
      Object.assign(span.style, { left: `${(100 * first) / d}%`, width: `${(100 * (last - first + PAD)) / d}%` });
      const pick = () => {
        selected = track.id;
        video.currentTime = first;
        paint();
        timeline();
      };
      return el("div", { class: `lane${track.on ? "" : " off"}${track.id === selected ? " selected" : ""}` },
        el("button", { onclick: pick }, nameOf(track)),
        el("div", { class: "track", onclick: pick }, span),
        canEdit && el("button", { onclick: () => { track.on = !track.on; changed(); }, "aria-pressed": String(track.on) }, track.on ? "hide: on" : "hide: off"),
        canEdit && el("button", { class: "danger", "aria-label": `remove ${nameOf(track)}`, onclick: () => { regions.tracks = regions.tracks.filter((x) => x !== track); changed(); } }, "✕"));
    }));
  }

  // Drag a box to move it, its corner to resize it, or empty space to add an area.
  layer.addEventListener("pointerdown", (down) => {
    if (!canEdit) return;
    down.preventDefault();
    video.pause();
    const bounds = layer.getBoundingClientRect();
    const at = (e) => [clamp((e.clientX - bounds.left) / bounds.width), clamp((e.clientY - bounds.top) / bounds.height)];
    const [sx, sy] = at(down);
    const box = down.target.closest(".box");
    let track = box && regions.tracks.find((x) => x.id === Number(box.dataset.id));
    const resizing = down.target.tagName === "I";
    const start = track && { ...boxAt(track, video.currentTime) };
    const move = (e) => {
      const [x, y] = at(e);
      if (!track) {
        if (Math.abs(x - sx) < 0.01 || Math.abs(y - sy) < 0.01) return;
        track = { id: Math.max(0, ...regions.tracks.map((k) => k.id)) + 1, on: true, keys: [] };
        regions.tracks.push(track);
      }
      let rect;
      if (!start) rect = { x: Math.min(sx, x), y: Math.min(sy, y), w: Math.abs(x - sx), h: Math.abs(y - sy) };
      else if (resizing) rect = { x: start.x, y: start.y, w: clamp(start.w + x - sx, 0.01, 1 - start.x), h: clamp(start.h + y - sy, 0.01, 1 - start.y) };
      else rect = { x: clamp(start.x + x - sx, 0, 1 - start.w), y: clamp(start.y + y - sy, 0, 1 - start.h), w: start.w, h: start.h };
      delete rect.t;
      selected = track.id;
      if (rect.w > 0 && rect.h > 0) setKey(track, video.currentTime, rect);
      changed();
    };
    const up = () => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", up);
      if (track) selected = track.id;
      paint();
    };
    addEventListener("pointermove", move);
    addEventListener("pointerup", up);
  });

  const step = (d) => {
    video.pause();
    video.currentTime = clamp(video.currentTime + d, 0, video.duration || 0);
  };
  const keys = (e) => {
    if (e.target.closest("input, textarea, select, button")) return;
    if (e.key === " ") video.paused ? video.play() : video.pause();
    else if (e.key === "ArrowLeft") step(-0.1);
    else if (e.key === "ArrowRight") step(0.1);
    else if (e.key === "Delete" && selected && canEdit) { regions.tracks = regions.tracks.filter((x) => x.id !== selected); changed(); }
    else return;
    e.preventDefault();
  };
  addEventListener("keydown", keys);
  cleanup.push(() => removeEventListener("keydown", keys));

  let frame;
  const loop = () => {
    seek.value = video.currentTime;
    paint();
    if (!video.paused) frame = requestAnimationFrame(loop);
  };
  video.addEventListener("play", loop);
  video.addEventListener("seeked", loop);
  video.addEventListener("loadeddata", () => { seek.max = video.duration; loop(); timeline(); });
  seek.addEventListener("input", () => { video.currentTime = Number(seek.value); });
  cleanup.push(() => cancelAnimationFrame(frame));
  buttons();

  const play = el("button", { onclick: () => (video.paused ? video.play() : video.pause()) }, "Play / pause");
  return [
    el("div", { class: "stage" }, video, layer),
    seek,
    wave,
    el("div", { class: "row" }, play, el("button", { onclick: () => step(-0.1) }, "◀ 0.1 s"), el("button", { onclick: () => step(0.1) }, "0.1 s ▶"),
      canEdit && find, canEdit && want("screens", "and screens"), canEdit && want("plates", "and number plates"), canEdit && save, canEdit && render,
      canEdit && el("button", { onclick: () => { if (seconds && !wave.hidden) addStretch(video.currentTime, Math.min(seconds, video.currentTime + 2)); } }, "Take out sound here")),
    soundList,
    speech,
    canEdit && el("p", { class: "muted" }, "Drag on the picture to add an area, drag an area to move it, its corner to resize it. Drag across the sound curve to take a stretch out. The detectors miss things: watch and listen to the whole video before saving."),
    kinds,
    lanes,
  ];
}

// Waits for the running job, then redraws the page.
function watch(itemId) {
  const timer = setInterval(act(async () => {
    const jobs = await get(`/api/items/${itemId}/jobs`);
    if (jobs.every((j) => j.status === "done" || j.status === "failed")) {
      clearInterval(timer);
      const last = jobs.at(-1);
      if (last?.status === "failed") toast(`${last.kind} failed: ${last.error}`);
      route();
    }
  }), 1500);
  cleanup.push(() => clearInterval(timer));
}

// ---- proofs ----

const b64d = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

/** Checks signature, inclusion of every line, and that the log only grew since this browser last looked. */
async function checkHistory(data) {
  const key = await parseKey((await get("/api/log/key")).key);
  const now = await openCheckpoint(data.checkpoint, key);
  const proven = await Promise.all(data.history.map(async (h) =>
    !!decodeEntry(h.data) && verifyInclusion(await leafHash(new TextEncoder().encode(h.data)), h.index, now.size, h.proof.map(b64d), now.root)));
  const remembered = localStorage[`checkpoint:${key.name}`];
  let grew = "first checkpoint this browser has seen";
  if (remembered) {
    const old = await openCheckpoint(remembered, key);
    const proof = old.size && old.size < now.size ? (await get(`/api/log/consistency?from=${old.size}&to=${now.size}`)).proof.map(b64d) : [];
    const ok = old.size <= now.size && (await verifyConsistency(old.size, now.size, proof, old.root, now.root).catch(() => false));
    grew = ok ? `extends what this browser saw before (${old.size} entries)` : null;
  }
  if (grew !== null) localStorage[`checkpoint:${key.name}`] = data.checkpoint;
  return { now, proven, grew, key };
}

function history(data) {
  const body = el("tbody");
  const summary = el("p", { class: "muted" }, "Checking proofs…");
  const describe = ({ type, ...rest }) => Object.entries(rest)
    .map(([k, v]) => k === "capture" ? `signed by the camera: ${v.seconds} s${v.closed ? "" : ", cut off"}, key ${v.tpm ? "in its TPM" : "kept as a file"}` : `${k}: ${typeof v === "object" && v ? `${v.name}, ${bytes(v.size)}` : v === null ? "none" : String(v).length > 20 ? `${String(v).slice(0, 16)}…` : v}`)
    .join(" · ");
  checkHistory(data).then(({ now, proven, grew, key }) => {
    const ok = proven.every(Boolean) && grew;
    summary.replaceChildren(tag(ok ? "proofs check out" : "PROOF FAILED", ok ? "ok" : "bad"),
      `${proven.filter(Boolean).length} of ${proven.length} entries are in the signed tree of ${now.size}; ${grew ?? "the log no longer extends what this browser saw before"}.`,
      el("br"), el("span", { class: "mono" }, `root ${hex(now.root)} · key ${key.name}`));
    body.querySelectorAll("tr").forEach((row, i) => row.lastChild.append(tag(proven[i] ? "in tree" : "not in tree", proven[i] ? "ok" : "bad")));
  }, (e) => summary.replaceChildren(tag("PROOF FAILED", "bad"), e.message));
  body.append(...data.history.map((h) => el("tr", {},
    el("td", {}, String(h.index)),
    el("td", {}, when(h.entry?.time)),
    el("td", {}, h.entry?.actor ?? "?"),
    el("td", {}, el("strong", {}, h.entry?.event.type.replaceAll("_", " ") ?? "unreadable"), el("div", { class: "mono muted" }, h.entry ? describe(h.entry.event) : "")),
    el("td", {}))));
  return card("History", summary, el("div", { class: "scroll" },
    el("table", {}, el("thead", {}, el("tr", {}, ["#", "Time", "Who", "What", "Proof"].map((h) => el("th", {}, h)))), body)));
}

// ---- item ----

async function itemPage(id) {
  const data = await get(`/api/items/${id}`);
  const item = data.item;
  const c = await get(`/api/cases/${item.case}`);
  const writer = c.role === "lead" || c.role === "contributor";
  const records = me.roles.includes("records");
  const parts = [
    el("p", {}, el("a", { href: `#/case/${item.case}` }, `← case ${item.case}`)),
    el("h1", {}, item.name),
    el("p", {}, item.source_item && el("a", { href: `#/item/${item.source_item}` }, tag("hidden copy of another item")),
      item.hold_reason && tag(`legal hold: ${item.hold_reason}`, "warn"),
      item.deleted_at && tag(`deleted ${when(item.deleted_at)}`, "bad"),
      el("span", { class: "muted" }, `${bytes(item.size)} · retention: ${when(item.retain_until)}`),
      el("br"), el("span", { class: "mono muted" }, `content root ${item.root}`)),
  ];

  if (c.role && !item.deleted_at && item.media_type.startsWith("video/")) {
    const state = await get(`/api/items/${id}/regions`);
    const video = el("video", { playsinline: true, preload: "auto" });
    try {
      video.src = await blobURL(`/api/items/${id}/preview`);
      parts.push(card(null, editor(id, video, state, writer)));
    } catch {
      parts.push(card(null, el("p", { class: "muted" }, "The preview is not ready, or this file is not a video that can be read.")));
    }
    const running = state.jobs.filter((j) => j.status === "queued" || j.status === "running");
    if (running.length) {
      parts.push(card(null, el("p", {}, tag("working", "warn"), running.map((j) => j.kind).join(", "))));
      watch(id);
    }
    const copies = state.jobs.filter((j) => j.result_item);
    if (copies.length) parts.push(card("Hidden copies", copies.map((j) => el("p", {}, el("a", { href: `#/item/${j.result_item}` }, "Open the copy")))));
  }

  const reason = el("input", { placeholder: "reason", required: true });
  const request = (path, method, extra = {}) => act(async () => {
    if (!reason.reportValidity()) return;
    await api(path, { method, json: { reason: reason.value, ...extra } });
    route();
  });
  if (!item.deleted_at && (records || c.role === "lead")) {
    parts.push(card("Keeping and deleting", el("div", { class: "row" }, reason,
      el("button", { onclick: request(`/api/items/${id}/hold`, item.hold_reason ? "DELETE" : "PUT") }, item.hold_reason ? "Release hold" : "Set legal hold"),
      records && el("button", { onclick: request(`/api/items/${id}/retention`, "PUT", { until: new Date().toISOString() }) }, "End retention now"),
      records && el("button", { class: "danger", onclick: request(`/api/items/${id}`, "DELETE") }, "Delete the content"))));
  }
  parts.push(history(data));
  view.replaceChildren(...parts.filter(Boolean));
}

// ---- routing ----

async function route() {
  cleanup.forEach((f) => f());
  cleanup = [];
  if (sessionStorage.token && !me) me = await get("/api/me").catch(() => null);
  if (!me) {
    who.replaceChildren();
    return signIn();
  }
  who.replaceChildren(el("span", {}, me.user), ...me.roles.map((r) => tag(r)), el("button", { onclick: signOut }, "Sign out"));
  const [, page, id] = location.hash.split("/");
  try {
    if (page === "case") await casePage(id);
    else if (page === "item") await itemPage(id);
    else await casesPage();
  } catch (e) {
    view.replaceChildren(card("Not available", el("p", {}, e.message), el("a", { href: "#/" }, "Back to the cases")));
  }
}

addEventListener("hashchange", () => route().then(() => view.focus()));
route();
