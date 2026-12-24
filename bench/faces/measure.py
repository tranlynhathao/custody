#!/usr/bin/env python3
"""How often is a face left visible? Measured on a sample of Open Images V7 validation.

Images are CC BY 2.0 and annotations CC BY 4.0; neither is stored in the repository.
    python3 bench/faces/measure.py --data DIR
"""
import argparse, csv, hashlib, json, platform, subprocess, sys, urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
BOXES = "https://storage.googleapis.com/openimages/v5/validation-annotations-bbox.csv"
IMAGE = "https://open-images-dataset.s3.amazonaws.com/validation/{}.jpg"
FACE = "/m/0dzct"  # "Human face"
SAMPLE = 500
MARGIN = 0.15  # as redact::MARGIN
GRID = 40


def fetch(url, path):
    if not path.exists():
        part = path.with_suffix(".part")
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


def covered(face, areas):
    """Share of the annotated box that lies under the pixelated areas."""
    x, y, w, h = face
    inside = 0
    for i in range(GRID):
        for j in range(GRID):
            px, py = x + (i + 0.5) / GRID * w, y + (j + 0.5) / GRID * h
            inside += any(a <= px <= a + c and b <= py <= b + d for a, b, c, d in areas)
    return inside / GRID**2


def grown(d):
    x, y, w, h = d[:4]
    return (x - w * MARGIN, y - h * MARGIN, w * (1 + 2 * MARGIN), h * (1 + 2 * MARGIN))


def iou(a, b):
    w = min(a[0] + a[2], b[0] + b[2]) - max(a[0], b[0])
    h = min(a[1] + a[3], b[1] + b[3]) - max(a[1], b[1])
    both = max(w, 0) * max(h, 0)
    return both / (a[2] * a[3] + b[2] * b[3] - both)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--data", type=Path, required=True)
    args = p.parse_args()
    images_dir = args.data / "images"
    images_dir.mkdir(parents=True, exist_ok=True)
    truth = faces_by_image(fetch(BOXES, args.data / "validation-boxes.csv"))
    # A fixed, unbiased choice: the images with the smallest hashes of their identifiers.
    chosen = sorted(truth, key=lambda k: hashlib.sha256(k.encode()).hexdigest())[:SAMPLE]
    paths = [str(fetch(IMAGE.format(k), images_dir / f"{k}.jpg")) for k in chosen]
    root = HERE.parent.parent
    run = subprocess.run(
        ["cargo", "run", "--release", "-q", "-p", "custody-video", "--example", "detect_images"],
        cwd=root, input="\n".join(paths) + "\n", capture_output=True, text=True, check=True)
    found = [json.loads(line) for line in run.stdout.splitlines()]

    rows = []
    for record in found:
        key = Path(record["path"]).stem
        for n, face in enumerate(truth[key]):
            row = {"image": key, "face": n, "height_px": round(face[3] * record["height"])}
            for mode in ("whole", "tiled"):
                for threshold in (0.3, 0.5, 0.7):
                    kept = [d for d in record[mode] if d[4] >= threshold]
                    row[f"{mode}_{threshold}_covered"] = round(covered(face, [grown(d) for d in kept]), 3)
                    row[f"{mode}_{threshold}_iou"] = round(max((iou(face, d[:4]) for d in kept), default=0), 3)
            rows.append(row)
    with open(HERE / "faces.csv", "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=rows[0].keys(), lineterminator="\n")
        w.writeheader()
        w.writerows(rows)

    sizes = [("all", 0, 10**9), ("under 32 px", 0, 32), ("32 to 95 px", 32, 96), ("96 px and over", 96, 10**9)]
    out = [f"{len(found)} images, {len(rows)} faces. Machine: {platform.machine()}, {platform.system()} {platform.release()}.", "",
           "Left visible = less than 80 % of the annotated box pixelated (margin 15 %).",
           "Times are wall clock on a busy machine: they compare the two searches and are not a benchmark.", "",
           "| Search | Threshold | " + " | ".join(n for n, *_ in sizes) + " | Areas per image | ms per image |",
           "|---|---|" + "---|" * (len(sizes) + 2)]
    for mode in ("whole", "tiled"):
        for threshold in (0.3, 0.5, 0.7):
            cells = []
            for _, low, high in sizes:
                group = [r for r in rows if low <= r["height_px"] < high]
                missed = sum(r[f"{mode}_{threshold}_covered"] < 0.8 for r in group)
                cells.append(f"{100 * missed / len(group):.1f} % of {len(group)}")
            areas = sum(sum(d[4] >= threshold for d in r[mode]) for r in found) / len(found)
            ms = sorted(r[f"{mode}_ms"] for r in found)[len(found) // 2]
            out.append(f"| {mode} | {threshold} | " + " | ".join(cells) + f" | {areas:.1f} | {ms:.0f} |")
    (HERE / "results.md").write_text("\n".join(out) + "\n")
    print("\n".join(out))


if __name__ == "__main__":
    sys.exit(main())
