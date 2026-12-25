#!/usr/bin/env python3
"""How often is a face left visible, and how much else is hidden? Open Images V7 validation.

Images are CC BY 2.0 and annotations CC BY 4.0; neither is stored in the repository.
    python3 bench/faces/measure.py run --data DIR      # detect (downloads, needs cargo)
    python3 bench/faces/measure.py report --data DIR   # choose a rule and measure it (numpy)

The rule that turns a person into a head area is chosen on 500 images (`tune`) and reported
on 500 others (`test`), so the reported numbers are not the ones that were optimised.
"""
import argparse, csv, hashlib, itertools, json, os, platform, subprocess, sys, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
BOXES = "https://storage.googleapis.com/openimages/v5/validation-annotations-bbox.csv"
IMAGE = "https://open-images-dataset.s3.amazonaws.com/validation/{}.jpg"
YOLOX = "https://github.com/Megvii-BaseDetection/YOLOX/releases/download/0.1.1rc0/yolox_{}.onnx"
MODELS = {"nano": 416, "tiny": 416, "s": 640}
FACE = "/m/0dzct"  # "Human face"
SAMPLE = 500
MARGIN = 0.15  # as redact::MARGIN
GRID = 320
# The choice: the fewest faces left visible while, beyond what hiding faces alone already hides,
# no more than this share of an average picture is hidden that is not an annotated face.
BUDGET = 0.05


def fetch(url, path):
    if not path.exists():
        part = path.with_name(path.name + ".part")
        urllib.request.urlretrieve(url, part)
        part.rename(path)
    return path


def faces_by_image(table):
    """Images whose faces are all single, real faces: no crowds, no drawings."""
    images, skip = {}, set()
    with open(table, newline="") as f:
        for r in csv.DictReader(f):
            if r["LabelName"] != FACE:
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
    truth = faces_by_image(fetch(BOXES, data / "validation-boxes.csv"))
    # A fixed, unbiased choice: the images with the smallest hashes of their identifiers.
    ordered = sorted(truth, key=lambda k: hashlib.sha256(k.encode()).hexdigest())
    sets = {"test": ordered[:SAMPLE], "tune": ordered[SAMPLE : 2 * SAMPLE]}
    chosen = sets["test"] + sets["tune"]
    if os.environ.get("TIMING_ONLY"):
        chosen = chosen[:60]
    with ThreadPoolExecutor(16) as pool:
        list(pool.map(lambda k: fetch(IMAGE.format(k), images / f"{k}.jpg"), chosen))
    models = []
    for name, side in MODELS.items():
        path = fetch(YOLOX.format(name), data / f"yolox_{name}.onnx")
        print(f"yolox_{name}.onnx sha256 {hashlib.sha256(path.read_bytes()).hexdigest()}", flush=True)
        models.append(f"{name}:{side}:{path}")
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "custody-video", "--example", "detect_images"],
                   cwd=ROOT, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target / "release/examples/detect_images"
    workers = max(1, (os.cpu_count() or 2))

    def part(i):
        paths = "".join(f"{images / f'{k}.jpg'}\n" for k in chosen[i::workers])
        return subprocess.run([binary, *models], input=paths, stdout=subprocess.PIPE, text=True, check=True).stdout

    # Alone on the machine, so that the times are those of one core doing nothing else.
    alone = "".join(f"{images / f'{k}.jpg'}\n" for k in chosen[:60])
    timing = subprocess.run([binary, *models], input=alone, stdout=subprocess.PIPE, text=True, check=True).stdout
    (data / "timing.jsonl").write_text(timing)
    if os.environ.get("TIMING_ONLY"):
        return
    with ThreadPoolExecutor(workers) as pool:
        lines = "".join(pool.map(part, range(workers))).splitlines()
    found = {Path(r["path"]).stem: r for r in map(json.loads, lines)}
    with open(data / "detections.jsonl", "w") as f:
        for name, keys in sets.items():
            for k in keys:
                record = found[k] | {"path": k, "set": name, "truth": truth[k]}
                f.write(json.dumps(record, separators=(",", ":")) + "\n")
    print(f"{len(found)} images on {platform.machine()} {platform.system()}, {workers} at a time")


def report(data):
    import numpy as np

    records = [json.loads(line) for line in open(data / "detections.jsonl")]
    sets = {name: [r for r in records if r["set"] == name] for name in ("tune", "test")}

    def cells(rect):
        x, y, w, h = rect
        c0, r0 = max(0, round(x * GRID)), max(0, round(y * GRID))
        c1, r1 = min(GRID, round((x + w) * GRID)), min(GRID, round((y + h) * GRID))
        return slice(r0, max(r1, r0 + 1)), slice(c0, max(c1, c0 + 1))

    def grown(x, y, w, h):
        return (x - w * MARGIN, y - h * MARGIN, w * (1 + 2 * MARGIN), h * (1 + 2 * MARGIN))

    def inside(face, person):
        """Is the centre of this face where the head of this person should be?"""
        cx, cy = face[0] + face[2] / 2, face[1] + face[3] / 2
        x, y, w, h = person[:4]
        return x <= cx <= x + w and y - 0.1 * h <= cy <= y + 0.45 * h

    def head(person, record, tall, wide, ratio):
        """The same arithmetic as person::head: top of the box, centred."""
        x, y, w, h = person[:4]
        aspect = record["width"] / record["height"]
        hh = min(h * tall, w * aspect * wide)
        hw = min(w, hh * ratio / aspect)
        return (x + (w - hw) / 2, y, hw, hh)

    def areas(record, rule):
        faces = [f for f in record["faces"] if f[4] >= rule["face"]]
        if rule.get("model"):
            if rule["closer"]:
                faces += [f for f in record[rule["model"] + "_closer"] if f[4] >= rule["face"]]
        out = [grown(*f[:4]) for f in faces]
        if rule.get("model"):
            for p in record[rule["model"]]:
                if p[4] < rule["person"]:
                    continue
                if rule["only_without_face"] and any(inside(f, p) for f in faces):
                    continue
                out.append(grown(*head(p, record, rule["tall"], rule["wide"], rule["ratio"])))
        return out

    def measure(records, rule, faces_out=None):
        left, outside, hidden, total = [], 0.0, 0.0, 0
        for record in records:
            mask = np.zeros((GRID, GRID), bool)
            for a in areas(record, rule):
                mask[cells(a)] = True
            real = np.zeros((GRID, GRID), bool)
            for face in record["truth"]:
                real[cells(grown(*face))] = True
            hidden += mask.mean()
            outside += (mask & ~real).mean()
            for n, face in enumerate(record["truth"]):
                covered = mask[cells(face)].mean()
                left.append((round(face[3] * record["height"]), covered < 0.8))
                if faces_out is not None:
                    faces_out.append((record["path"], n, left[-1][0], round(float(covered), 3)))
        sizes = [("all", 0, 10**9), ("under 32 px", 0, 32), ("32 to 95 px", 32, 96), ("96 px and over", 96, 10**9)]
        rates = {}
        for name, low, high in sizes:
            group = [missed for px, missed in left if low <= px < high]
            rates[name] = (sum(group) / len(group), len(group))
        return {"rates": rates, "outside": outside / len(records), "hidden": hidden / len(records)}

    faces_only = {"face": 0.3, "model": None}
    rules = [faces_only | {"face": t} for t in (0.1, 0.15, 0.2, 0.3)]
    grid = itertools.product(
        MODELS, (0.2, 0.3, 0.5, 0.7), (True, False), (True, False), (0.3, 0.2),
        (0.14, 0.18, 0.24, 0.3), (0.5, 0.7, 0.9), (0.8, 1.1))
    for model, person, only, closer, face, tall, wide, ratio in grid:
        rules.append({"model": model, "person": person, "only_without_face": only, "closer": closer,
                      "face": face, "tall": tall, "wide": wide, "ratio": ratio})
    scored = []
    for i, rule in enumerate(rules):
        m = measure(sets["tune"], rule)
        scored.append((m["rates"]["all"][0], m["outside"], i))
        if i % 500 == 0:
            print(f"{i}/{len(rules)}", file=sys.stderr, flush=True)

    base_outside = measure(sets["tune"], faces_only)["outside"]

    def best(budget, keep=lambda r: True):
        ok = [(left, out, i) for left, out, i in scored if out <= base_outside + budget and keep(rules[i])]
        return rules[min(ok)[2]] if ok else None

    chosen = best(BUDGET)
    old = faces_only
    rows = [("Faces only, as before", old)]
    for name in MODELS:
        rows.append((f"Faces and heads, YOLOX-{name}, best within +{BUDGET:.0%}", best(BUDGET, lambda r: r.get("model") == name)))
    for budget in (0.02, 0.10, 0.20):
        rows.append((f"Best within +{budget:.0%}", best(budget)))

    def line(label, rule):
        m = measure(sets["test"], rule)
        cells_ = [f"{100 * m['rates'][n][0]:.1f} %" for n in m["rates"]]
        return f"| {label} | " + " | ".join(cells_) + f" | {100 * m['outside']:.1f} % | {100 * m['hidden']:.1f} % |"

    base = measure(sets["test"], old)["rates"]
    head_ = "| " + " | ".join(f"{n} ({base[n][1]})" for n in base) + " | Hidden that is no annotated face | Hidden in all |"
    ms = {k: sorted(r[f"{k}_ms"] for r in records)[len(records) // 2] for k in ("faces", *MODELS)}
    out = [
        f"Chosen on {len(sets['tune'])} images, measured on {len(sets['test'])} others. A face counts as left visible when less than 80 % of its annotated box is pixelated; areas have a 15 % margin.",
        "The two right columns are the average share of the whole picture. Heads turned away are not annotated as faces, so hiding one counts in them.",
        "",
        "| Rule " + head_,
        "|---|" + "---|" * (len(base) + 2),
        *[line(label, rule) for label, rule in [*rows, ("**Chosen**", chosen)] if rule],
        "",
        f"Chosen rule: `{json.dumps(chosen)}`.",
        f"Rules tried: {len(rules)}. The budget of a rule is how much more of the picture it may hide than faces alone do on the choosing set ({100 * base_outside:.1f} %). Median time per image on the machine that ran the detectors (one core each): "
        + ", ".join(f"{k} {v:.0f} ms" for k, v in ms.items()) + ".",
    ]
    (HERE / "results.md").write_text("\n".join(out) + "\n")
    print("\n".join(out))
    rows_out, before = [], []
    measure(sets["test"], chosen, rows_out)
    measure(sets["test"], old, before)
    with open(HERE / "faces.csv", "w", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(["image", "face", "height_px", "covered_faces_only", "covered_chosen"])
        w.writerows((*b, c[3]) for b, c in zip(before, rows_out))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("step", choices=["run", "report"])
    p.add_argument("--data", type=Path, required=True)
    args = p.parse_args()
    {"run": run, "report": report}[args.step](args.data)


if __name__ == "__main__":
    main()
