#!/usr/bin/env python3
"""How often is a screen or a number plate left readable, and how much else is hidden?
Open Images V7 validation.

Images are CC BY 2.0 and annotations CC BY 4.0; neither is stored in the repository.
    python3 bench/things/measure.py run --data DIR      # detect (downloads, needs cargo)
    python3 bench/things/measure.py report --data DIR   # choose a rule and measure it (numpy)

As for faces, a rule is chosen on one set of images and reported on another.
"""
import argparse, csv, hashlib, json, os, platform, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE.parent / "faces"))
from measure import BOXES, IMAGE, fetch  # noqa: E402

KINDS = {
    # Television, computer monitor, laptop, mobile phone, tablet computer.
    "screens": ("/m/07c52", "/m/02522", "/m/01c648", "/m/050k8", "/m/0bh9flk"),
    # Vehicle registration plate.
    "plates": ("/m/01jfm_",),
}
SAMPLE = 500
# What redact.rs adds around each area, and how much of a box must be hidden for it not to count.
MARGIN, COVERED = 0.15, 0.8
# A rule may hide at most this share of a picture that is no annotated thing: what the face search
# hides beyond the faces.
MOST_HIDDEN = 0.11


def boxes_by_image(table, labels):
    """Images whose things of these labels are all single real ones: no groups, no drawings."""
    images, skip = {}, set()
    with open(table, newline="") as f:
        for r in csv.DictReader(f):
            if r["LabelName"] not in labels:
                continue
            if r["IsGroupOf"] == "1" or r["IsDepiction"] == "1":
                skip.add(r["ImageID"])
                continue
            x0, x1, y0, y1 = (float(r[k]) for k in ("XMin", "XMax", "YMin", "YMax"))
            images.setdefault(r["ImageID"], []).append((x0, y0, x1 - x0, y1 - y0))
    return {k: v for k, v in images.items() if k not in skip}


def run(data):
    images = data / "images"
    images.mkdir(parents=True, exist_ok=True)
    table = fetch(BOXES, data / "validation-boxes.csv")
    truth, sets = {}, {}
    for kind, labels in KINDS.items():
        truth[kind] = boxes_by_image(table, labels)
        ordered = sorted(truth[kind], key=lambda k: hashlib.sha256(k.encode()).hexdigest())
        half = min(SAMPLE, len(ordered) // 2)
        sets[kind] = {"test": ordered[:half], "tune": ordered[half : 2 * half]}
        print(f"{kind}: {len(ordered)} images with them, {half} to choose on and {half} to measure on", flush=True)
    chosen = sorted({k for s in sets.values() for keys in s.values() for k in keys})
    with ThreadPoolExecutor(16) as pool:
        list(pool.map(lambda k: fetch(IMAGE.format(k), images / f"{k}.jpg"), chosen))
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "custody-video", "--example", "detect_things"],
                   cwd=ROOT, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target / "release/examples/detect_things"
    workers = max(1, (os.cpu_count() or 2))

    def part(i):
        paths = "".join(f"{images / f'{k}.jpg'}\n" for k in chosen[i::workers])
        return subprocess.run([binary], input=paths, stdout=subprocess.PIPE, text=True, check=True).stdout

    with ThreadPoolExecutor(workers) as pool:
        lines = "".join(pool.map(part, range(workers))).splitlines()
    found = {Path(r["path"]).stem: r for r in map(json.loads, lines)}
    with open(data / "detections.jsonl", "w") as f:
        for kind, halves in sets.items():
            for name, keys in halves.items():
                for k in keys:
                    record = found[k] | {"path": k, "kind": kind, "set": name, "truth": truth[kind][k]}
                    f.write(json.dumps(record, separators=(",", ":")) + "\n")
    print(f"{len(found)} images on {platform.machine()} {platform.system()}, {workers} at a time")


def merged(boxes):
    """As redact::merged: one box around all finds of the same thing."""
    kept = []
    for b in boxes:
        for i, k in enumerate(kept):
            w = min(k[0] + k[2], b[0] + b[2]) - max(k[0], b[0])
            h = min(k[1] + k[3], b[1] + b[3]) - max(k[1], b[1])
            both = max(w, 0) * max(h, 0)
            if both > 0.3 * (k[2] * k[3] + b[2] * b[3] - both):
                x, y = min(k[0], b[0]), min(k[1], b[1])
                kept[i] = (x, y, max(k[0] + k[2], b[0] + b[2]) - x, max(k[1] + k[3], b[1] + b[3]) - y)
                break
        else:
            kept.append(tuple(b[:4]))
    return kept


def measure(records, areas):
    """The share of things less than 80 % covered, by height, and how much else is hidden."""
    import numpy as np

    grid = 320

    def cells(x, y, w, h):
        c0, r0 = max(0, round(x * grid)), max(0, round(y * grid))
        c1, r1 = min(grid, round((x + w) * grid)), min(grid, round((y + h) * grid))
        return slice(r0, max(r1, r0 + 1)), slice(c0, max(c1, c0 + 1))

    def grown(x, y, w, h):
        return (x - w * MARGIN, y - h * MARGIN, w * (1 + 2 * MARGIN), h * (1 + 2 * MARGIN))

    left, outside = [], 0.0
    for record in records:
        mask = np.zeros((grid, grid), bool)
        for a in areas(record):
            mask[cells(*grown(*a[:4]))] = True
        real = np.zeros((grid, grid), bool)
        for f in record["truth"]:
            real[cells(*grown(*f[:4]))] = True
        outside += (mask & ~real).mean()
        for f in record["truth"]:
            left.append((round(f[3] * record["height"]), mask[cells(*f)].mean() < COVERED))

    def share(lo, hi):
        chosen = [missed for px, missed in left if lo <= px < hi]
        return (sum(chosen) / len(chosen) if chosen else float("nan")), len(chosen)

    return {"all": share(0, 1e9), "small": share(0, 32), "middle": share(32, 96), "large": share(96, 1e9),
            "outside": outside / len(records)}


def screen_rule(score):
    return lambda r: [s for s in r["screens"] if s[4] >= score]


def plate_rule(plate, writing):
    """`None` leaves that detector out."""
    def areas(r):
        found = [] if plate is None else [p for p in r["plates"] if p[4] >= plate]
        if writing is not None:
            found += [w for w in r["writing"] if w[4] >= writing]
        return merged(found)
    return areas


def table(rows):
    out = ["| | Things | Left visible | under 32 px | 32 to 95 px | 96 px and over | Hidden that is no annotated thing |",
           "|---|---|---|---|---|---|---|"]
    for name, m in rows:
        cells = " | ".join(f"{100 * m[k][0]:.1f} %" if m[k][1] else "-" for k in ("all", "small", "middle", "large"))
        out.append(f"| {name} | {m['all'][1]} | {cells} | {100 * m['outside']:.1f} % |")
    return out


def report(data):
    records = [json.loads(line) for line in open(data / "detections.jsonl")]
    sets = {(k, s): [r for r in records if r["kind"] == k and r["set"] == s] for k in KINDS for s in ("tune", "test")}
    choices = {
        "screens": [(f"score {t}", screen_rule(t)) for t in (0.02, 0.05, 0.1, 0.2, 0.3, 0.5)],
        "plates": [(f"plate {p or '-'}, writing {w or '-'}", plate_rule(p, w))
                   for p in (None, 0.05, 0.2, 0.5, 0.8) for w in (None, 0.3, 0.5, 0.7) if p or w],
    }
    out = [
        "Open Images V7 validation. A screen or plate counts as left visible when less than 80 % of its annotated box "
        "would be pixelated; areas have a 15 % margin. Screens are YOLOX-s's television, laptop and telephone. Plates are "
        "searched on each vehicle YOLOX-s finds, by LPD-YuNet and by the text detector of PP-OCRv3, which also hides other "
        f"writing on vehicles. A rule is chosen on one set of images, the fewest left visible while hiding at most "
        f"{100 * MOST_HIDDEN:.0f} % of a picture that is no annotated thing, and measured on another.",
    ]
    for kind, rules in choices.items():
        tune = [(name, rule, measure(sets[kind, "tune"], rule)) for name, rule in rules]
        allowed = [c for c in tune if c[2]["outside"] <= MOST_HIDDEN]
        name, rule, _ = min(allowed, key=lambda c: (c[2]["all"][0], c[2]["outside"]))
        test = measure(sets[kind, "test"], rule)
        out += ["", f"## {kind.title()}", "",
                f"Chosen on {len(sets[kind, 'tune'])} images: **{name}**. On the other {len(sets[kind, 'test'])}:", "",
                *table([("measured", test)]), "", "Every rule, on the choosing images:", "",
                *table([(n, m) for n, _, m in tune])]
    (HERE / "results.md").write_text("\n".join(out) + "\n")
    print("\n".join(out))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("step", choices=["run", "report"])
    p.add_argument("--data", type=Path, required=True)
    args = p.parse_args()
    run(args.data) if args.step == "run" else report(args.data)


if __name__ == "__main__":
    main()
