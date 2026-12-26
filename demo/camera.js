// The recording a camera signed second by second, as a strip: one frame for each second, and
// what happens to the chain when one of them is altered. All the checking is verify.js.
import { certificates, pieceHashes, toB64, verify } from "./verify.js";

const $ = (id) => document.getElementById(id);
const make = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter((c) => c !== null && c !== undefined && c !== false));
  return node;
};
const load = async (path) => {
  const response = await fetch(`sample-camera/${path}`);
  if (!response.ok) throw new Error(`sample-camera/${path}: ${response.status}`);
  return response;
};
const text = new TextEncoder();

const bundle = await (await load("bundle.json")).json();
const [{ item, path, links }] = bundle.items;
const footage = new Uint8Array(await (await load(path)).arrayBuffer());
const [logKey, witness, camera, maker] = await Promise.all(["log.pub", "witness.pub", "camera.pub", "tpm-maker.pem"].map(async (p) => (await (await load(p)).text()).trim()));
const tpmMakers = certificates(maker);
// The newest signed link as the witness holds it, sent by the camera and not by the service.
const heard = [await (await load("heard.link")).text()];

const linkOf = (note) => JSON.parse(note.split("\n")[1]);
// Every link but the last carries one second; the last, empty, closes the recording.
const seconds = links.length - 1;

/** The footage cut where the links say. */
function cut(data, notes) {
  let at = 0;
  return notes.map((note) => {
    const piece = data.slice(at, at + linkOf(note).size);
    at += piece.length;
    return piece;
  });
}
const joined = (pieces) => {
  const all = new Uint8Array(pieces.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const piece of pieces) {
    all.set(piece, at);
    at += piece.length;
  }
  return all;
};

/** A link signed with a key made here and now: the signature is sound, the signer is not the camera. */
async function forged(link) {
  const name = camera.split("+")[0];
  const pair = await crypto.subtle.generateKey("Ed25519", false, ["sign", "verify"]);
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  const id = new Uint8Array(await crypto.subtle.digest("SHA-256", new Uint8Array([...text.encode(name), 10, 1, ...raw]))).slice(0, 4);
  const signed = `custody-camera/v1\n${JSON.stringify(link)}\n`;
  const signature = new Uint8Array(await crypto.subtle.sign("Ed25519", pair.privateKey, text.encode(signed)));
  return `${signed}\n\u2014 ${name} ${toB64(new Uint8Array([...id, ...signature]))}\n`;
}

// The fourth second is the one that is tried on.
const TRIED = 3;
const changes = {
  [`Change second ${TRIED + 1}`]: (s) => (s.pieces[TRIED][s.pieces[TRIED].length >> 1] ^= 1),
  [`Cut second ${TRIED + 1} out`]: (s) => {
    s.links.splice(TRIED, 1);
    s.pieces.splice(TRIED, 1);
  },
  [`Swap seconds ${TRIED} and ${TRIED + 1}`]: (s) => {
    for (const list of [s.links, s.pieces]) [list[TRIED - 1], list[TRIED]] = [list[TRIED], list[TRIED - 1]];
  },
  "Stop after 5 seconds": (s) => {
    s.links.splice(5);
    s.pieces.splice(5);
  },
  [`Fake second ${TRIED + 1} and sign it`]: async (s) => {
    s.pieces[TRIED][s.pieces[TRIED].length >> 1] ^= 1;
    const sha256 = (await pieceHashes(s.pieces[TRIED], [s.links[TRIED]]))[0];
    s.links[TRIED] = await forged({ ...linkOf(s.links[TRIED]), sha256 });
  },
};

const fresh = () => ({ links: [...links], pieces: cut(footage, links) });
let turn = 0;

async function show(state) {
  const mine = ++turn;
  const altered = structuredClone(bundle);
  altered.items[0].links = state.links;
  const data = joined(state.pieces);
  const { findings } = await verify(altered, new Map([[item, data]]), { pinnedKey: logKey, witnesses: [witness], cameras: [camera], tpmMakers, heard });
  const hashes = await pieceHashes(data, state.links);
  if (mine !== turn) return;

  const failed = findings.filter((f) => f.status === "fail");
  const chain = failed.find((f) => f.check === "recording.chain");
  const at = chain && /^link (\d+) /.exec(chain.detail);
  // Where the chain breaks, if it does: nothing after that place is vouched for.
  const breaks = at ? Number(at[1]) : Infinity;
  const changed = state.links.findIndex((note, i) => i < seconds && linkOf(note).size && linkOf(note).sha256 !== hashes[i]);

  $("seconds").replaceChildren(...Array.from({ length: seconds }, (_, i) => {
    const note = state.links[i];
    const link = note && linkOf(note);
    let mark = "signed";
    if (!link || !link.size) mark = "not here";
    else if (i === breaks) mark = "chain breaks";
    else if (i > breaks) mark = "not vouched for";
    else if (hashes[i] !== link.sha256) mark = "changed";
    const bad = mark !== "signed";
    const picture = make("span", { className: "picture" });
    if (link?.size) picture.style.backgroundPositionX = `${(100 * link.seq) / (seconds - 1)}%`;
    const button = make("button", { type: "button", ariaLabel: `second ${i + 1}: ${mark}. Change it` },
      picture,
      make("b", { textContent: link?.size ? `second ${link.seq + 1}` : "—" }),
      make("code", { textContent: link?.size ? link.sha256.slice(0, 8) : "" }),
      make("span", { className: "mark", textContent: mark }));
    button.disabled = !link?.size;
    button.addEventListener("click", async () => {
      const next = fresh();
      next.pieces[i][next.pieces[i].length >> 1] ^= 1;
      press(null);
      await show(next);
      $("seconds").querySelectorAll("button")[i].focus();
    });
    return make("li", { className: bad ? (mark === "not vouched for" || mark === "not here" ? "gone" : "broken") : "" }, button);
  }));

  const number = breaks + 1;
  let why = "";
  if (chain?.detail.includes("not signed by this camera")) why = `Second ${number} carries a sound signature, but not the camera's.`;
  else if (at) why = `The chain breaks at second ${number}: what follows does not continue from the link before, so a second was taken out or moved.`;
  else if (chain) why = `The camera signed ${seconds} seconds and the service wrote that in its log; only ${state.links.filter((n) => linkOf(n).size).length} are here.`;
  else if (changed >= 0) why = `Second ${changed + 1} is not what was filmed: its bytes no longer give the hash signed at that moment.`;
  else if (failed.length) why = failed[0].detail;
  $("camera-verdict").classList.toggle("broken", failed.length > 0);
  $("camera-word").textContent = failed.length ? "Broken" : "Intact";
  $("camera-why").textContent = failed.length ? why : `${seconds} seconds, each signed and in order, and the file is second for second what the camera signed.`;
  // What the chip itself adds, when the recording holds.
  const kinds = { "recording.tpm": "Key", "recording.clock": "Clock", "recording.heard": "Witness" };
  $("camera-chip").replaceChildren(...findings.filter((f) => f.check in kinds)
    .map((f) => make("li", { className: f.status }, make("b", { textContent: kinds[f.check] }), ` ${f.detail}`)));
}

const press = (chosen) => {
  for (const b of $("camera-attacks").children) b.ariaPressed = String(b === chosen);
};
const buttons = Object.entries(changes).map(([label, alter]) => {
  const button = make("button", { type: "button", textContent: label, ariaPressed: "false" });
  button.addEventListener("click", async () => {
    const state = fresh();
    await alter(state);
    press(button);
    await show(state);
  });
  return button;
});
const undo = make("button", { type: "button", textContent: "Undo" });
undo.addEventListener("click", () => {
  press(null);
  show(fresh());
});
$("camera-attacks").replaceChildren(...buttons, undo);
$("camera").hidden = false;
await show(fresh());
